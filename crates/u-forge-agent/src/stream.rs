pub(crate) mod http;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::sync::Arc;

use futures::StreamExt;
use rig::agent::{MultiTurnStreamItem, StreamingError, StreamingResult};
use rig::completion::{PromptError, message::ToolResultContent};
use rig::streaming::{StreamedAssistantContent, StreamedUserContent, StreamingPrompt};
use u_forge_core::lemonade::{
    ChatEvent, ChatEventSink, ChatRunContext, ChatRunError, ChatRunHandle, ChatRunOutcome,
    ChatUsage,
};
use u_forge_core::{MutationRun, ReasoningPolicy};

use crate::agent::{AgentParams, GraphAgent, HistoryMessage};
use crate::budget::{BudgetController, BudgetTermination};

/// Mutations commit through the normal tools. Their optional embedding work
/// cannot recursively queue behind its own chat, so coalesce changed IDs and
/// run it after Rig releases the grant, under the same parent cancellation.
#[derive(Clone)]
pub(crate) struct AgentTools {
    next_mutation: Arc<std::sync::Mutex<MutationDelivery>>,
    ontology: Arc<u_forge_core::EffectiveOntology>,
    pub(crate) cancellation: u_forge_core::queue::CancellationToken,
    pending: Arc<std::sync::Mutex<DeferredEmbeddings>>,
}

#[derive(Default)]
struct DeferredEmbeddings {
    hints: HashSet<u_forge_core::ObjectId>,
    sweep: bool,
}

impl AgentTools {
    // Rig's sequential dispatch orders both mutation tools in one namespace.
    // Provider IDs still correlate messages, never persisted operations.
    pub(crate) fn issue(&self) -> MutationDelivery {
        let mut next = self.next_mutation.lock().expect("mutation cursor poisoned");
        let delivery = next.clone();
        next.slot += 1;
        delivery
    }

    pub(crate) fn advance_selection(
        &self,
        request: &u_forge_core::MutationRequest,
        receipt: &u_forge_core::MutationReceipt,
    ) {
        let mut next = self.next_mutation.lock().expect("mutation cursor poisoned");
        request.advance_selection(&mut next.run, receipt);
    }

    pub(crate) fn new(
        run: MutationRun,
        ontology: Arc<u_forge_core::EffectiveOntology>,
        cancellation: u_forge_core::queue::CancellationToken,
    ) -> Self {
        Self {
            next_mutation: Arc::new(std::sync::Mutex::new(MutationDelivery { run, slot: 0 })),
            ontology,
            cancellation,
            pending: Default::default(),
        }
    }

    pub(crate) fn check_revision(
        &self,
        edit: &u_forge_core::GraphEdit,
    ) -> Result<(), u_forge_core::EditError> {
        if !std::ptr::eq(self.ontology.as_ref(), edit.ontology()) {
            return Err(u_forge_core::EditError::OntologyChanged);
        }
        Ok(())
    }

    pub(crate) fn defer(&self, refreshed: Option<Vec<u_forge_core::ObjectId>>) {
        let mut pending = self.pending.lock().expect("pending indexing poisoned");
        if let Some(ids) = refreshed {
            pending.hints.extend(ids);
        } else {
            pending.sweep = true;
        }
    }

    pub(crate) fn take_pending(&self) -> Option<u_forge_core::EmbeddingPlan> {
        let work = std::mem::take(&mut *self.pending.lock().expect("pending indexing poisoned"));
        if work.sweep {
            Some(u_forge_core::EmbeddingPlan::embed_all())
        } else if !work.hints.is_empty() {
            Some(u_forge_core::EmbeddingPlan::rechunk(
                work.hints.into_iter().collect(),
            ))
        } else {
            None
        }
    }
}

/// Host-supplied Rig ToolContext extension for redelivery outside a stream.
#[derive(Clone)]
pub struct MutationDelivery {
    pub run: MutationRun,
    pub slot: u64,
}

pub struct AgentRunRequest {
    pub model_id: String,
    pub prompt: String,
    pub history: Vec<HistoryMessage>,
    pub reasoning: ReasoningPolicy,
    pub params: AgentParams,
    pub context: ChatRunContext,
}

impl GraphAgent {
    /// Start the whole Rig operation, including profile acquisition, on Tokio.
    pub fn start_run(self: Arc<Self>, request: AgentRunRequest) -> ChatRunHandle {
        self.start_with_provider(request, None)
    }

    pub fn start_with_provider(
        self: Arc<Self>,
        request: AgentRunRequest,
        provider: Option<u_forge_core::lemonade::LemonadeChatProvider>,
    ) -> ChatRunHandle {
        let run = match self.graph.begin_mutation_run(None, true) {
            Ok(run) => run,
            Err(error) => {
                return request
                    .context
                    .start(move |_| async move { Err(ChatRunError::Agent(error.to_string())) });
            }
        };
        self.start_bound(request, provider, run)
    }

    /// Retries supply the original binding, captured before model admission.
    pub fn start_bound(
        self: Arc<Self>,
        request: AgentRunRequest,
        provider: Option<u_forge_core::lemonade::LemonadeChatProvider>,
        run: MutationRun,
    ) -> ChatRunHandle {
        let parent = request.context.cancellation.clone();
        // Capture before waiting for admission. Prompt and tools share one immutable view.
        let (mut budget, history) =
            self.prepare_budget(&request.prompt, &request.history, &request.params);
        if let Some(id) = run.selection() {
            budget.bind_selection(id);
        }
        let tools = AgentTools::new(run, budget.ontology.clone(), parent);
        request.context.start(move |mut sink| async move {
            let chat = sink
                .agent_chat(self.connection.clone(), &request.model_id)
                .await
                .map_err(|e| ChatRunError::Runtime(format!("{e:#}")))?;
            let chat = match provider {
                Some(provider) => chat.with_provider(&provider),
                None => chat,
            };
            let agent = self
                .build_agent_with_params(
                    &request.model_id,
                    request.reasoning,
                    &request.params,
                    &tools,
                    budget.clone(),
                    chat,
                )
                .map_err(|e| ChatRunError::Agent(format!("{e:#}")))?;
            let rig_history = rig_history(&history);
            let stream = agent
                .stream_prompt(&request.prompt)
                .history(rig_history)
                .tool_concurrency(1)
                .max_turns(request.params.max_tool_turns)
                .await;
            let outcome = drive_turns(stream, &sink, &budget).await;
            drop(agent);
            self.finish_indexing(&tools).await;
            outcome
        })
    }
}

pub(crate) fn rig_history(history: &[HistoryMessage]) -> Vec<rig::completion::message::Message> {
    use rig::completion::message::Message;
    history
        .iter()
        .map(|m| match m.role.as_str() {
            "assistant" => Message::assistant(&m.content),
            "system" => Message::system(&m.content),
            _ => Message::user(&m.content),
        })
        .collect()
}

fn agent_error(
    error: StreamingError,
    stop: Option<BudgetTermination>,
    diagnostics: u_forge_core::lemonade::AgentBudgetDiagnostics,
) -> ChatRunError {
    // Rig counts all model calls, including the final answer. Discard the
    // prompt and history carried by this error at the provider boundary.
    if let StreamingError::Prompt(e) = &error
        && let PromptError::MaxTurnsError { max_turns, .. } = **e
    {
        return ChatRunError::TurnLimit { max_turns };
    }

    // Only a deliberate hook stop can turn cancellation into a policy outcome.
    // A transport/tool failure must not inherit a pending repeat observation.
    if matches!(&error, StreamingError::Prompt(e) if matches!(**e, PromptError::PromptCancelled { .. }))
    {
        match stop {
            Some(BudgetTermination::Budget(reason)) => {
                return ChatRunError::ContextOverflow {
                    reason,
                    diagnostics,
                };
            }
            Some(BudgetTermination::Repeat(reason)) => {
                return ChatRunError::RepeatStop {
                    reason,
                    diagnostics,
                };
            }
            None => (),
        }
    }
    match error {
        StreamingError::Completion(_) => ChatRunError::Provider(error.to_string()),
        StreamingError::Prompt(ref e) if matches!(**e, PromptError::CompletionError(_)) => {
            ChatRunError::Provider(error.to_string())
        }
        _ => ChatRunError::Agent(error.to_string()),
    }
}

pub(crate) async fn drive_turns<R>(
    mut stream: StreamingResult<R>,
    sink: &ChatEventSink,
    budget: &BudgetController,
) -> ChatRunOutcome {
    loop {
        // A ready stream may yield multiple items in one executor poll. Do not
        // poll Rig into a write tool after the consumer has gone away.
        sink.check_open()?;
        let item = stream
            .next()
            .await
            .ok_or(ChatRunError::Incomplete("Agent"))?
            .map_err(|e| agent_error(e, budget.termination(), budget.diagnostics()))?;
        match item {
            MultiTurnStreamItem::StreamAssistantItem(content) => match content {
                StreamedAssistantContent::Text(t) => {
                    sink.send(ChatEvent::TextDelta(t.text)).await?
                }
                StreamedAssistantContent::Reasoning(r) => {
                    for chunk in &r.content {
                        if let rig::completion::message::ReasoningContent::Text { text, .. } = chunk
                        {
                            sink.send(ChatEvent::ReasoningDelta(text.clone())).await?;
                        }
                    }
                }
                StreamedAssistantContent::ReasoningDelta { reasoning, .. } => {
                    sink.send(ChatEvent::ReasoningDelta(reasoning)).await?
                }
                StreamedAssistantContent::ToolCall {
                    tool_call,
                    internal_call_id,
                } => {
                    let args_display = serde_json::to_string_pretty(&tool_call.function.arguments)
                        .unwrap_or_else(|_| tool_call.function.arguments.to_string());
                    sink.send(ChatEvent::ToolCallStart {
                        internal_id: internal_call_id,
                        name: tool_call.function.name,
                        args_display,
                    })
                    .await?;
                }
                _ => (),
            },
            MultiTurnStreamItem::StreamUserItem(StreamedUserContent::ToolResult {
                tool_result,
                internal_call_id,
            }) => {
                let content = tool_result
                    .content
                    .iter()
                    .filter_map(ToolResultContent::as_text)
                    .collect::<Vec<_>>()
                    .join("\n");
                sink.send(ChatEvent::ToolResult {
                    internal_id: internal_call_id,
                    content,
                })
                .await?;
            }
            MultiTurnStreamItem::FinalResponse(response) => {
                let usage = response.usage();
                if usage.total_tokens > 0 {
                    sink.send(ChatEvent::Usage(ChatUsage {
                        prompt_tokens: usage.input_tokens.min(u32::MAX as u64) as u32,
                        completion_tokens: usage.output_tokens.min(u32::MAX as u64) as u32,
                        total_tokens: usage.total_tokens.min(u32::MAX as u64) as u32,
                    }))
                    .await?;
                }
                sink.send(ChatEvent::AgentDiagnostics(budget.diagnostics()))
                    .await?;
                return Ok(Some(response.output().to_string()));
            }
            _ => (),
        }
    }
}
