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
    lemonade::{ChatEvent, ChatEventSink, ChatRunError, ChatUsage, chat::AgentChat},
};

#[cfg(test)]
use u_forge_core::schema::EffectiveOntology;

#[cfg(test)]
mod tests;

pub(super) struct Snapshot {
    pub evidence: Option<u_forge_core::search::ChatContext>,
    pub model: String,
    pub history: Vec<Value>,
    pub params: AgentParams,
    pub reasoning: ReasoningPolicy,
    #[cfg(test)]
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
    #[cfg(test)]
    pub(super) fn fit(
        &self,
        context: &Conversation,
        loaded: Option<usize>,
        citing: bool,
    ) -> Result<(Value, usize)> {
        let budget = self.budget();
        self.fit_request(context, loaded, citing, &budget, &mut None)
    }

    #[cfg(test)]
    pub(super) fn budget(&self) -> ContextHook {
        ContextHook::new(
            &self.params,
            self.ontology.clone(),
            self.params.system_prompt.clone().unwrap_or_default(),
            &self.prompt,
            crate::estimate_tokens(""),
        )
    }

    fn fit_request(
        &self,
        context: &Conversation,
        loaded: Option<usize>,
        citing: bool,
        budget: &ContextHook,
        evidence: &mut Option<u_forge_core::search::ChatContext>,
    ) -> Result<(Value, usize)> {
        let mut messages = self.history.clone();
        messages.extend(
            context
                .messages
                .iter()
                .map(wire_message)
                .collect::<Result<Vec<_>>>()?,
        );
        let tools = context
            .tools
            .iter()
            .map(|tool| json!({"type":"function", "function":tool}))
            .collect::<Vec<_>>();
        let definitions =
            estimate_tool_definitions(&tools.iter().map(Value::to_string).collect::<Vec<_>>());
        if let Some(tokens) = loaded {
            budget.set_loaded_context(tokens);
        }
        let (system, input, reserve) = if self.params.assistant_mode == AssistantMode::Chat {
            ensure!(
                tools.is_empty() && context.messages.len() == 1,
                "Chat requires one tool-free answer"
            );
            budget.fit_chat_wire(
                &mut messages,
                evidence.as_mut().context("missing Best Match context")?,
            )?
        } else {
            budget.fit_wire(&mut messages, definitions, citing)?
        };
        if !system.is_empty() {
            messages.insert(0, json!({"role":"system","content":system}));
        }
        let mut body = GraphAgent::build_request_additional_params(&self.params, self.reasoning);
        body["model"] = json!(self.model);
        body["stream"] = json!(true);
        body["stream_options"] = json!({"include_usage":true});
        body["messages"] = Value::Array(messages);
        if self.params.assistant_mode != AssistantMode::Chat {
            body["tools"] = Value::Array(tools);
        }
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

/// Poll the producer and Pi together under ChatRunContext. A Stop drops the
/// factory, the current stream and the prompt together, not a detached task.
#[cfg(test)]
pub(super) async fn drive(
    snapshot: Snapshot,
    chat: AgentChat,
    first_delta: Option<tokio::sync::oneshot::Sender<()>>,
    sink: ChatEventSink,
    tool: Arc<dyn AgentTool>,
) -> Result<String> {
    let budget = snapshot.budget();
    let plugin = if snapshot.params.assistant_mode == AssistantMode::Tool {
        None
    } else {
        Some(code_plugin()?)
    };
    drive_with(
        snapshot,
        chat,
        first_delta,
        &sink,
        &budget,
        plugin,
        |turn| turn.context.tools.push(tool),
    )
    .await
}

pub(crate) const GRAPH_CODE: &str = concat!(
    "Async body: `return await graph.read({op:'stats'});` or end with `return await main();` ",
    "API: `return help();` or `return help('graph.read');` tools.read returns JSON text. ",
    "Saved: await macro(name, params). Await before reading fields. Resolve full names; clarify ambiguity. ",
    "Exact miss isn't absence. Try `return help('graph.resolve');` or ",
    "`const r=await graph.search({mode:'fts',query:'Mara'}); return {fts:r.outcomes.fts,coverage:r.coverage,matches:r.hits.map(h=>[h.name,h.object_type])};` ",
    "Use graph.node(hit) on confirmed hits. For resolved a,b and label type, ",
    "use edges, not graph.items: `const links=[]; await graph.relatedPages(a,page=>{ ",
    "links.push(...page.items.filter(e=>e.direction==='out' && e.to===b.id && e.edge_type===type)); });` ",
    "Choose e from links by e.from_anchor?.collection AND e.from_anchor?.key for keyed sources. ",
    "Personal speech: `return await graph.viewpoint({viewpoint_id:b.id,subject_id:a.id});` ",
    "Use 'speech' records, not GM facts. ",
    "Requested edits only: merge changes into metadata: ",
    "`await graph.edit({op:'update',version:e.version,edge:{edge_type:e.edge_type,",
    "from:{id:e.from,anchor:e.from_anchor??null},to:{id:e.to,anchor:e.to_anchor??null}},",
    "metadata:{...e.metadata,...changes}});` ",
    "Await writes in order. Only committed receipts establish saves, even after errors. ",
    "Read back with graph.related and return the verified fields. No RegExp. ",
    "Bindings use 1 of 128 native calls."
);

impl GraphAgent {
    pub(crate) fn start_chat(
        self: Arc<Self>,
        request: crate::AgentRunRequest,
        provider: Option<u_forge_core::lemonade::LemonadeChatProvider>,
    ) -> u_forge_core::lemonade::ChatRunHandle {
        let cancellation = request.context.cancellation.clone();
        let connection = self.connection.clone();
        let base = request
            .params
            .system_prompt
            .as_deref()
            .unwrap_or(&self.base_prompt);
        let budget = ContextHook::new(
            &request.params,
            Default::default(),
            crate::budget::compose_preamble(
                base,
                "Answer from the supplied universe excerpts. You cannot change records. Link names inline as [Name](cite:exact-handle) using only supplied handles.",
                "",
            ),
            &request.prompt,
            estimate_tool_definitions(&[]),
        );
        request.context.start_after(
            async move {
                let world = self
                    .graph
                    .world_id()
                    .map_err(|e| ChatRunError::Agent(e.to_string()))?;
                let evidence = self
                    .search_config
                    .best_match(None, None, None)
                    .run(
                        &self.graph,
                        &self.queue,
                        self.hq_queue.as_deref(),
                        &request.prompt,
                        cancellation,
                        u_forge_core::search::SearchCaller::User,
                    )
                    .await
                    .and_then(|response| response.into_chat_context(world))
                    .map_err(|e| {
                        ChatRunError::Agent(format!(
                            "Best Match failed: {e:#}. Retry this message."
                        ))
                    })?;
                Ok(Snapshot {
                    model: request.model_id,
                    params: request.params,
                    reasoning: request.reasoning,
                    #[cfg(test)]
                    ontology: Default::default(),
                    prompt: request.prompt,
                    history: wire_history(&request.history),
                    evidence: Some(evidence),
                })
            },
            move |snapshot, mut sink| async move {
                let connection = connection
                    .ok_or_else(|| ChatRunError::Agent("No answer model configured".into()))?;
                let chat = sink
                    .agent_chat(connection, &snapshot.model)
                    .await
                    .map_err(|e| ChatRunError::Runtime(format!("{e:#}")))?;
                let chat = match provider {
                    Some(provider) => chat.with_provider(&provider),
                    None => chat,
                };
                let result = drive_with(snapshot, chat, None, &sink, &budget, None, |_| {}).await;
                finish(result, &budget, &sink).await
            },
        )
    }

    pub(crate) fn start_pi(
        self: Arc<Self>,
        request: crate::AgentRunRequest,
        provider: Option<u_forge_core::lemonade::LemonadeChatProvider>,
        binding: u_forge_core::MutationRun,
    ) -> (
        u_forge_core::lemonade::ChatRunHandle,
        crate::WriteReportHandle,
    ) {
        // Bind before admission: this snapshot and its mutation cursor span
        // every script, direct call, and continuation of the accepted send.
        let mut budget = self.prepare_budget(&request.prompt, &request.params);
        if let Some(id) = binding.selection() {
            budget.bind_selection(id);
        }
        let mut tools = crate::stream::AgentTools::new(
            binding,
            budget.ontology.clone(),
            request.context.cancellation.clone(),
        );
        tools.progress = Some(budget.progress.clone());
        let report = tools.writes.handle(self.graph.clone());
        let snapshot = Snapshot {
            evidence: None,
            model: request.model_id,
            params: request.params,
            reasoning: request.reasoning,
            #[cfg(test)]
            ontology: tools.ontology.clone(),
            prompt: request.prompt,
            history: wire_history(&request.history),
        };
        let run = request.context.start_assistant(move |mut sink| async move {
            let mode = snapshot.params.assistant_mode;
            let plugin = match mode {
                AssistantMode::Chat => unreachable!("Chat starts before binding"),
                AssistantMode::Tool => None,
                AssistantMode::Hybrid => code_plugin().ok(),
                AssistantMode::Code => {
                    Some(code_plugin().map_err(|e| ChatRunError::Agent(format!("{e:#}")))?)
                }
            };
            let scripting = plugin.is_some();
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            if scripting {
                budget.include_macros(&self.macros);
                budget.include_code_mode();
                if self.documents.is_some() {
                    budget.include_documents();
                }
            }
            let connection = self
                .connection
                .clone()
                .ok_or_else(|| ChatRunError::Agent("No answer model configured".into()))?;
            let chat = sink
                .agent_chat(connection, &snapshot.model)
                .await
                .map_err(|e| ChatRunError::Runtime(format!("{e:#}")))?;
            let chat = match provider {
                Some(provider) => chat.with_provider(&provider),
                None => chat,
            };
            let catalog = self.with_chat_search(&chat);
            let result = drive_with(snapshot, chat, None, &sink, &budget, plugin, |turn| {
                #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
                if scripting {
                    saved::install(turn, &catalog, &tools, budget.clone());
                    return;
                }
                ordinary::install(
                    &mut turn.context.tools,
                    &catalog,
                    &tools,
                    ordinary::Invocation::Tool,
                );
            })
            .await;
            self.finish_indexing(&tools).await;
            finish(result, &budget, &sink).await
        });
        (run, report)
    }
}

pub(crate) fn wire_history(history: &[crate::HistoryMessage]) -> Vec<Value> {
    history
        .iter()
        .map(|item| {
            let role = match item.role.as_str() {
                "assistant" | "system" => &item.role,
                _ => "user",
            };
            json!({"role":role,"content":item.content})
        })
        .collect()
}

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error("model call limit reached")]
    Limit(usize),
    #[error("{0}")]
    Provider(String),
}

pub(super) async fn finish(
    result: Result<String>,
    budget: &ContextHook,
    sink: &ChatEventSink,
) -> u_forge_core::lemonade::ChatRunOutcome {
    use crate::budget::BudgetTermination;
    let diagnostics = budget.diagnostics();
    let answer = result.map_err(|error| {
        match error.downcast_ref::<Failure>() {
            Some(Failure::Provider(message)) => return ChatRunError::Provider(message.clone()),
            Some(Failure::Limit(max_turns)) => {
                return ChatRunError::TurnLimit {
                    max_turns: *max_turns,
                };
            }
            None => (),
        }
        match budget.termination() {
            Some(BudgetTermination::Budget(reason)) => ChatRunError::ContextOverflow {
                reason,
                diagnostics: budget.diagnostics(),
            },
            Some(BudgetTermination::Repeat(reason)) => ChatRunError::RepeatStop {
                reason,
                diagnostics: budget.diagnostics(),
            },
            None => ChatRunError::Agent(format!("{error:#}")),
        }
    })?;
    sink.send(ChatEvent::AgentDiagnostics(diagnostics)).await?;
    budget.finish_answer(sink, answer).await
}

fn observe_calls(turn: &mut Turn, budget: &ContextHook) {
    let before = turn.config.before_tool_call.take();
    let admit = budget.clone();
    turn.config.before_tool_call = Some(Arc::new(move |call, token| {
        if rpi_agent::tool_program_observation::current_observation().is_none()
            && !admit.admit_tool(&call.tool_call.name, &call.tool_call.arguments.to_string())
        {
            return Box::pin(async {
                Some(rpi_agent::BeforeToolCallResult {
                    block: true,
                    terminate: true,
                    ..Default::default()
                })
            });
        }
        match &before {
            Some(hook) => hook(call, token),
            None => Box::pin(async { None }),
        }
    }));
    let after = turn.config.after_tool_call.take();
    let observe = budget.clone();
    turn.config.after_tool_call = Some(Arc::new(move |call, token| {
        let nested = rpi_agent::tool_program_observation::current_observation().is_some();
        let name = call.tool_call.name.clone();
        observe
            .progress
            .host_result(&name, &call.tool_call.arguments, call.result, call.is_error);
        let raw = call.result.clone();
        let error = call.is_error;
        let update = after.as_ref().map(|hook| hook(call, token));
        let budget = observe.clone();
        Box::pin(async move {
            let mut result = match update {
                Some(future) => future.await,
                None => None,
            };
            if !nested {
                let mut delivered = raw;
                if let Some(content) = result.as_ref().and_then(|update| update.content.clone()) {
                    delivered.content = content;
                }
                let text = Content::text_only(&delivered.into_content(), "");
                let error = result
                    .as_ref()
                    .and_then(|update| update.is_error)
                    .unwrap_or(error);
                if let Some(rewrite) = budget.observe_tool(&name, text, !error) {
                    let update = result.get_or_insert_with(Default::default);
                    update.content = Some(vec![rpi_agent::TextContentOrImage::text(rewrite)]);
                }
            }
            result
        })
    }));
}

pub(super) async fn drive_with(
    snapshot: Snapshot,
    chat: AgentChat,
    mut first_delta: Option<tokio::sync::oneshot::Sender<()>>,
    sink: &ChatEventSink,
    budget: &ContextHook,
    plugin: Option<Arc<dyn AgentTool>>,
    configure: impl FnOnce(&mut Turn),
) -> Result<String> {
    let mut snapshot = snapshot;
    let mut evidence = snapshot.evidence.take();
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
        observe_calls(&mut turn, budget);
        turn
    };
    let run = prompt(
        builder,
        snapshot.params.assistant_mode,
        vec![],
        || plugin.context("native Pi Code Mode unavailable"),
        &snapshot.prompt,
    );
    let dispatch = async {
        while let Some((mut context, mut producer, publish)) = rx.recv().await {
            // Describe the environment installed for this turn before fit counts
            // and serializes the same declarations. Bare Pi keeps its native API.
            if !budget.base_preamble().is_empty()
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
            sink.check_open().map_err(|e| anyhow::anyhow!("{e:?}"))?;
            ensure!(budget.termination().is_none(), "agent stopped");
            let limit = snapshot.params.max_tool_turns;
            if limit != u_forge_core::ChatConfig::default_max_tool_turns()
                && budget.diagnostics().model_calls >= limit
            {
                return Err(Failure::Limit(limit).into());
            }
            if let Some(Message::ToolResult(last)) = batch.last() {
                budget.finish_batch(&last.tool_name, last.is_error);
                ensure!(budget.termination().is_none(), "agent stopped");
            }
            for tool in &mut context.tools {
                if let Some(spec) = crate::tools::validation::find(&tool.name) {
                    tool.parameters = rpi_ai::Schema::new(spec.parameters());
                }
            }
            let (body, input) = snapshot.fit_request(
                &context,
                sink.loaded_context(),
                budget.has_script_sources(),
                budget,
                &mut evidence,
            )?;
            let mut reply =
                AssistantMessage::empty(model.api.clone(), &model.provider, &model.id, 0);
            producer
                .push(Event::Start {
                    partial: Arc::new(reply.clone()),
                })
                .await;
            let reason = stream(
                chat.stream_fitted(body, input),
                &mut producer,
                &mut reply,
                sink,
                publish,
                &mut first_delta,
                evidence.take(),
            )
            .await
            .map_err(|e| Failure::Provider(format!("{e:#}")))?;
            budget.observe_assistant(&serde_json::to_string(&reply.content)?);
            for part in &reply.content {
                if let Content::ToolCall(call) = part {
                    sink.send(ChatEvent::ToolCallStart {
                        internal_id: call.id.clone(),
                        // Desktop history recognizes script envelopes as run_js.
                        // Pi and its continuations keep the native tool identity.
                        name: if executes(&call.name, &call.arguments) {
                            "run_js".into()
                        } else {
                            call.name.clone()
                        },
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
    mut evidence: Option<u_forge_core::search::ChatContext>,
) -> Result<DoneReason> {
    let blocks = blocks
        .map_ok(bytes::Bytes::from)
        .map_err(std::io::Error::other);
    let mut events = std::pin::pin!(sse_stream::SseByteStream::new(blocks));
    let chat_only = evidence.is_some();
    let mut calls = BTreeMap::<u64, Call>::new();
    let mut finish = None;
    let mut usage = None;
    // [DONE] is not settlement. Wait for AgentChat EOF before giving Pi a
    // terminal message that could start a tool or another dispatch.
    while let Some(event) = events.next().await {
        let Some(data) = event?.data else {
            continue;
        };
        if let Some(context) = evidence.take() {
            sink.send(ChatEvent::ContextUsed(context))
                .await
                .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        }
        if data == "[DONE]" {
            continue;
        }
        let chunk: Value = serde_json::from_str(&data)?;
        if !chunk["usage"].is_null() {
            // Snapshots and the usage-only trailer describe the same completion.
            usage = Some(serde_json::from_value(chunk["usage"].clone())?);
        }
        let choice = &chunk["choices"][0];
        let delta = &choice["delta"];
        if let Some(text) = delta["reasoning_content"]
            .as_str()
            .or_else(|| delta["reasoning"].as_str())
            .filter(|s| !s.is_empty())
        {
            sink.send(ChatEvent::ReasoningDelta(text.into()))
                .await
                .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        }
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
                // A continuing name distinguishes equal ID fragments ("1" +
                // "1") from a repeated identity. Arguments always accumulate.
                let name = part["function"]["name"].as_str().unwrap_or_default();
                let continues_name = !call.name.is_empty() && !name.is_empty() && call.name != name;
                if let Some(id) = part["id"].as_str()
                    && (call.id != id || continues_name)
                {
                    call.id.push_str(id);
                }
                if call.name != name {
                    call.name.push_str(name);
                }
                call.args
                    .push_str(part["function"]["arguments"].as_str().unwrap_or_default());
            }
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            finish = Some(reason.to_owned());
        }
    }
    ensure!(
        !chat_only || (calls.is_empty() && finish.as_deref() != Some("tool_calls")),
        "Chat cannot run tool calls. No changes were made."
    );
    for call in calls.into_values() {
        ensure!(
            !call.id.is_empty() && !call.name.is_empty(),
            "incomplete tool call"
        );
        // A settled call with malformed JSON is a tool error, not a lost
        // completion. Keep the text as a string: Pi rejects it against our
        // object schemas and pairs the error without repairing or running it.
        let args = serde_json::from_str(&call.args).unwrap_or(Value::String(call.args));
        reply
            .content
            .push(Content::tool_call(call.id, call.name, args));
    }
    let reason = match finish.as_deref() {
        Some("stop") => DoneReason::Stop,
        Some("tool_calls") => DoneReason::ToolUse,
        reason => anyhow::bail!("incomplete completion: {reason:?}"),
    };
    if let Some(usage) = usage {
        record_usage(sink, reply, usage).await?;
    }
    Ok(reason)
}
