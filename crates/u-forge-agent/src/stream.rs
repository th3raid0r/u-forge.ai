pub(crate) mod http;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::sync::Arc;

use futures::StreamExt;
use rig::agent::{MultiTurnStreamItem, StreamingResult};
use rig::completion::PromptError;
use rig::streaming::{Item, StreamEvent};
use u_forge_core::lemonade::{
    ChatEvent, ChatEventSink, ChatRunContext, ChatRunError, ChatRunHandle, ChatRunOutcome,
    ChatUsage,
};
use u_forge_core::{AssistantMode, MutationRun, ReasoningPolicy};

use crate::agent::{AgentParams, GraphAgent, HistoryMessage};
use crate::budget::{BudgetTermination, ContextHook};

/// Mutations commit through the normal tools. Their optional embedding work
/// cannot recursively queue behind its own chat, so coalesce changed IDs and
/// run it after Rig releases the grant, under the same parent cancellation.
#[derive(Clone)]
pub(crate) struct AgentTools {
    pub(crate) writes: crate::report::WriteLog,
    next_mutation: Arc<std::sync::Mutex<MutationDelivery>>,
    pub(crate) ontology: Arc<u_forge_core::EffectiveOntology>,
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub(crate) worker: Option<std::path::PathBuf>,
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
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            worker: None,
            cancellation,
            writes: Default::default(),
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

/// Explicit host binding for redelivery outside a stream.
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
        self.start_bound_reported(request, provider, run).0
    }

    /// Keep the second handle until completion, including on Stop or a tool limit.
    pub fn start_bound_reported(
        self: Arc<Self>,
        request: AgentRunRequest,
        provider: Option<u_forge_core::lemonade::LemonadeChatProvider>,
        run: MutationRun,
    ) -> (ChatRunHandle, crate::WriteReportHandle) {
        let parent = request.context.cancellation.clone();
        // Capture before waiting for admission. Prompt and tools share one immutable view.
        let mut budget = self.prepare_budget(&request.prompt, &request.params);
        if let Some(id) = run.selection() {
            budget.bind_selection(id);
        }
        let tools = AgentTools::new(run, budget.ontology.clone(), parent);
        let report = tools.writes.handle(self.graph.clone());
        let chat = request.context.start_assistant(move |mut sink| async move {
            if let Some(tokens) = sink.loaded_context() {
                budget.set_loaded_context(tokens);
            }
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            let tools = {
                let mut tools = tools;
                if request.params.assistant_mode != AssistantMode::Tool
                    && let Some(path) = &self.worker
                    && crate::tools::code_mode::available(path.clone()).await
                {
                    tools.worker = Some(path.clone());
                    budget.include_macros(&self.macros);
                    budget.include_code_mode();
                }
                tools
            };
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            let ready = tools.worker.is_some();
            #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
            let ready = false;
            if request.params.assistant_mode == AssistantMode::Code && !ready {
                return Err(ChatRunError::Agent(
                    "Code mode requires a ready u-forge-js-worker beside the desktop on Linux x86-64. The helper is missing, busy or failed to start.".into(),
                ));
            }
            let chat = sink
                .agent_chat(self.connection.clone(), &request.model_id)
                .await
                .map_err(|e| ChatRunError::Runtime(format!("{e:#}")))?;
            let chat = match provider {
                Some(provider) => chat.with_provider(&provider),
                None => chat,
            };
            let agent = self.build_agent_with_params(
                &request.model_id,
                request.reasoning,
                &request.params,
                &tools,
                budget.clone(),
                chat,
            );
            let rig_history = rig_history(&request.history);
            let stream = agent
                .prompt(request.prompt)
                .history(rig_history)
                .tool_concurrency(1)
                .max_turns(request.params.max_tool_turns)
                .stream();
            let outcome = drive_turns(stream, &sink, &budget).await;
            drop(agent);
            self.finish_indexing(&tools).await;
            outcome
        });
        (chat, report)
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
    error: PromptError,
    stop: Option<BudgetTermination>,
    diagnostics: u_forge_core::lemonade::AgentBudgetDiagnostics,
) -> ChatRunError {
    // Rig counts all model calls, including the final answer. Discard the
    // prompt and history carried by this error at the provider boundary.
    if let PromptError::MaxTurns { max_turns, .. } = error {
        return ChatRunError::TurnLimit { max_turns };
    }

    // Only a deliberate hook stop can turn cancellation into a policy outcome.
    // A transport/tool failure must not inherit a pending repeat observation.
    if matches!(&error, PromptError::Cancelled { .. }) {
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
    // The streaming driver may surface a typed report rather than the
    // original provider error (including for denied continuation requests).
    use rig::error::ErrorKind;
    match error {
        PromptError::Provider(_) => ChatRunError::Provider(error.to_string()),
        PromptError::Report(ref report)
            if matches!(
                report.kind,
                ErrorKind::Http
                    | ErrorKind::Json
                    | ErrorKind::Url
                    | ErrorKind::Request
                    | ErrorKind::Response
                    | ErrorKind::Provider
                    | ErrorKind::ProviderResponse
                    | ErrorKind::Timeout
            ) =>
        {
            ChatRunError::Provider(error.to_string())
        }
        _ => ChatRunError::Agent(error.to_string()),
    }
}

/// The exact text appended to an answer and the IDs that produced it.
/// Script output is not verified provenance or a commit receipt.
#[derive(Debug)]
pub struct ScriptSources {
    pub suffix: String,
    pub entries: std::collections::BTreeMap<String, u_forge_core::ObjectId>,
}

/// Reconstruct the same suffix from a delivered or stored run_js value.
pub fn script_sources(value: &str) -> Option<ScriptSources> {
    #[derive(serde::Deserialize)]
    struct Cited {
        #[serde(rename = "sourceIds")]
        ids: std::collections::BTreeMap<String, u_forge_core::ObjectId>,
    }
    // Serde also accepts a positional sequence for a struct. A result such
    // as [{}] is a list of facts, not an explicit request to clear sources.
    if !value.trim_start().starts_with('{') {
        return None;
    }
    let cited = serde_json::from_str::<Cited>(value).ok()?;
    let mut text = String::new();
    for (label, id) in &cited.ids {
        if text.is_empty() {
            text.push_str("\n\nScript sources:");
        }
        text.push_str(&format!("\n- {label}: `{id}`"));
    }
    Some(ScriptSources {
        suffix: text,
        entries: cited.ids,
    })
}

impl ContextHook {
    // Reads and errors leave prior citations intact. Only an explicit map
    // replaces them, including an empty map to clear them.
    pub(crate) fn observe_script_value(&self, value: &str) {
        if let Some(sources) = script_sources(value) {
            self.set_script_sources(sources.suffix);
        }
    }

    pub(crate) async fn finish_answer(
        &self,
        sink: &ChatEventSink,
        mut answer: String,
    ) -> ChatRunOutcome {
        let sources = self.take_script_sources();
        if !sources.is_empty() {
            answer.push_str(&sources);
            sink.send(ChatEvent::TextDelta(sources)).await?;
        }
        Ok(Some(answer))
    }
}

pub(crate) async fn drive_turns(
    mut stream: StreamingResult,
    sink: &ChatEventSink,
    budget: &ContextHook,
) -> ChatRunOutcome {
    let mut awaiting_script = budget.force_code_mode;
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
            MultiTurnStreamItem::StreamAssistantItem(Item::Event(StreamEvent::Text {
                text,
                ..
            })) if !awaiting_script => sink.send(ChatEvent::TextDelta(text)).await?,
            MultiTurnStreamItem::StreamAssistantItem(Item::Event(StreamEvent::Reasoning {
                text,
                ..
            })) => sink.send(ChatEvent::ReasoningDelta(text)).await?,
            MultiTurnStreamItem::ToolCall { tool_call } => {
                sink.send(ChatEvent::ToolCallStart {
                    internal_id: tool_call.id.to_string(),
                    name: tool_call.function.name.to_string(),
                    args_display: serde_json::to_string_pretty(&tool_call.function.arguments)
                        .unwrap_or_default(),
                })
                .await?;
            }
            MultiTurnStreamItem::ToolResult { tool_result } => {
                let content = tool_result
                    .content
                    .iter()
                    .map(|p| p.to_text("[image]"))
                    .collect::<Vec<_>>()
                    .join("\n");
                // A provider may ignore tool_choice or request an unknown tool.
                // Only the host's successful run_js envelope permits an answer.
                // Let Rig deliver failures too: the model can correct a bad
                // lookup in another script without switching to typed tools.
                if !tool_result.is_error
                    && tool_result.name.as_str() == "run_js"
                    && let Ok(result) = serde_json::from_str::<serde_json::Value>(&content)
                    && let Some(value) = result["value"].as_str()
                {
                    awaiting_script = false;
                    budget.observe_script_value(value);
                }
                sink.send(ChatEvent::ToolResult {
                    internal_id: tool_result.call.to_string(),
                    content,
                })
                .await?;
            }
            // Emit reported usage per model call. Missing earlier calls
            // must not turn a partial sum into a purported run total.
            MultiTurnStreamItem::CompletionCall(call) => {
                let usage = call.usage;
                if usage.total_tokens.unwrap_or_default() > 0 {
                    sink.send(ChatEvent::Usage(ChatUsage {
                        prompt_tokens: usage.input_tokens.unwrap_or_default().min(u32::MAX as u64)
                            as u32,
                        completion_tokens: usage
                            .output_tokens
                            .unwrap_or_default()
                            .min(u32::MAX as u64) as u32,
                        total_tokens: usage.total_tokens.unwrap_or_default().min(u32::MAX as u64)
                            as u32,
                    }))
                    .await?;
                }
            }
            MultiTurnStreamItem::FinalResponse(_) if awaiting_script => {
                return Err(ChatRunError::Agent(
                    "Code mode requires a successful run_js call. Check any tool results for errors and committed edits.".into(),
                ));
            }
            MultiTurnStreamItem::FinalResponse(response) => {
                sink.send(ChatEvent::AgentDiagnostics(budget.diagnostics()))
                    .await?;
                return budget.finish_answer(sink, response.output()).await;
            }
            _ => (),
        }
    }
}
