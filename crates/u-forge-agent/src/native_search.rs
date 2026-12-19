//! Only the staged native CPU route reaches this agent. The normal provider
//! is never constructed as a completion model or used as a fallback here.

#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex};

use anyhow::ensure;
use rig::{
    AgentBuilder,
    agent::{AgentHook, HookContext, StepEventKind, ToolCall, ToolCallAction},
    completion::{
        CompletionError, CompletionModel, CompletionRequest, CompletionResponse, GetTokenUsage,
        Usage, message::Message,
    },
    providers::openai,
    streaming::{
        RawStreamingChoice, RawStreamingToolCall, StreamingCompletionResponse, StreamingPrompt,
    },
    tool::{Tool, ToolContext, ToolOutput},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use u_forge_core::{
    KnowledgeGraph,
    lemonade::{
        ChatRunError, ChatRunHandle, ChatUsage, NativeAnswer, NativeCall, NativeSearchOptions,
        NativeSearchPolicy, NativeSearchRun, StagedNativeSearch,
    },
    search::SearchResponse,
};

use crate::{
    GraphAgent,
    budget::{BudgetController, estimate_tool_definitions},
    stream::{AgentRunRequest, drive_turns, rig_history},
    tools::{HybridSearchArgs, ToolError, format_search_response, validation},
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
        params.budget.context_tokens = params.budget.context_tokens.min(route.context_tokens());
        let spec = validation::find(validation::HYBRID_NAME).expect("registered hybrid search");
        let definitions = [json!({"type":"function", "function":spec.definition()}).to_string()];
        let budget = BudgetController::new(
            params.budget.clone(),
            graph.ontology(),
            system_prompt,
            "Use search_hybrid once to look up relevant facts, then answer from the result.".into(),
            request.prompt.clone(),
            request
                .history
                .iter()
                .map(|message| message.content.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            estimate_tool_definitions(&definitions),
        );
        let history = rig_history(&request.history);
        let original = normalize_messages(
            None,
            history
                .iter()
                .cloned()
                .chain([Message::user(&request.prompt)]),
        )?;
        Ok(route.start(
            graph,
            NativeSearchPolicy { validate, present },
            request.context.cancellation,
            move |run, sink| async move {
                let flow = Arc::new(Mutex::new(Phase::First(original)));
                let stage = Stage {
                    run,
                    flow: flow.clone(),
                };
                let mut builder = AgentBuilder::new(stage.clone())
                    .preamble(&budget.base_preamble())
                    .add_hook(budget.clone())
                    .add_hook(stage)
                    .tool(NativeTool(flow.clone()))
                    .max_tokens(params.max_tokens.unwrap_or(256));
                if let Some(temp) = params.temperature {
                    builder = builder.temperature(temp);
                }
                if let Some(additional) = Self::build_additional_params(&params) {
                    builder = builder.additional_params(additional);
                }
                let agent = builder.build();
                let stream = agent
                    .stream_prompt(&request.prompt)
                    .history(history)
                    .max_turns(params.max_tool_turns.min(2))
                    .await;
                // This staged route has a fixed ceiling, not the interactive
                // Tool turns setting. Don't direct users to change it.
                let outcome = match drive_turns(stream, &sink, &budget).await {
                    Err(ChatRunError::TurnLimit { max_turns }) => {
                        return Err(ChatRunError::Agent(format!(
                            "Native search reached its turn limit ({max_turns})."
                        )));
                    }
                    other => other?,
                };
                if !matches!(*flow.lock().expect("native search state"), Phase::Finished) {
                    return Err(ChatRunError::Incomplete("native Rig answer"));
                }
                Ok(outcome)
            },
        ))
    }
}

fn validate(raw: &Value) -> anyhow::Result<NativeSearchOptions> {
    let args: HybridSearchArgs = validation::decode(validation::HYBRID_NAME, raw.clone())?;
    Ok(NativeSearchOptions {
        limit: args.limit.unwrap_or(3),
        alpha: args.alpha.unwrap_or(0.5).clamp(0.0, 1.0),
        rerank: args.rerank.unwrap_or(true),
    })
}

fn present(response: SearchResponse) -> anyhow::Result<String> {
    Ok(format_search_response(
        "Hybrid",
        &response.query,
        response.results,
        &response.outcomes,
    )?)
}

enum Phase {
    First(Vec<Value>),
    Waiting,
    Offered(NativeCall),
    Armed(NativeCall),
    Answer(NativeAnswer),
    Finished,
}

#[derive(Clone)]
struct Stage {
    run: NativeSearchRun,
    flow: Arc<Mutex<Phase>>,
}

impl AgentHook for Stage {
    fn observes(&self, event: StepEventKind) -> bool {
        event == StepEventKind::ToolCall
    }

    async fn on_tool_call(&self, _: &HookContext, event: ToolCall<'_>) -> ToolCallAction {
        let mut phase = self.flow.lock().expect("native search state");
        let Phase::Offered(call) = std::mem::replace(&mut *phase, Phase::Waiting) else {
            return ToolCallAction::stop("native Rig search is single-use");
        };
        if event.tool_name != validation::HYBRID_NAME
            || event.tool_call_id != Some(call.id())
            || serde_json::from_str::<Value>(event.args).ok().as_ref() != Some(call.arguments())
        {
            return ToolCallAction::stop("uncorrelated native Rig tool call");
        }
        *phase = Phase::Armed(call);
        ToolCallAction::run()
    }
}

struct NativeTool(Arc<Mutex<Phase>>);

impl Tool for NativeTool {
    const NAME: &'static str = validation::HYBRID_NAME;
    type Args = Value;
    type Output = ToolOutput;
    type Error = ToolError;

    fn description(&self) -> String {
        validation::find(Self::NAME)
            .expect("registered hybrid search")
            .description
            .into()
    }

    fn parameters(&self) -> Value {
        validation::find(Self::NAME)
            .expect("registered hybrid search")
            .parameters()
    }

    async fn call(&self, _: &mut ToolContext, raw: Self::Args) -> Result<Self::Output, ToolError> {
        validate(&raw)?;
        let call = {
            let mut phase = self.0.lock().expect("native search state");
            match std::mem::replace(&mut *phase, Phase::Waiting) {
                Phase::Armed(call) if call.arguments() == &raw => call,
                _ => {
                    return Err(anyhow::anyhow!(
                        "native tool was not authorized for these arguments"
                    )
                    .into());
                }
            }
        };
        let (result, answer) = call.search().await.map_err(anyhow::Error::from)?;
        *self.0.lock().expect("native search state") = Phase::Answer(answer);
        Ok(ToolOutput::text(result))
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct NativeUsage(Usage);

impl GetTokenUsage for NativeUsage {
    fn token_usage(&self) -> Usage {
        self.0
    }
}

impl From<ChatUsage> for NativeUsage {
    fn from(usage: ChatUsage) -> Self {
        Self(Usage {
            input_tokens: usage.prompt_tokens.into(),
            output_tokens: usage.completion_tokens.into(),
            total_tokens: usage.total_tokens.into(),
            ..Usage::new()
        })
    }
}

impl CompletionModel for Stage {
    type Response = ();
    type StreamingResponse = NativeUsage;
    type Client = Self;

    fn make(client: &Self::Client, _model: impl Into<String>) -> Self {
        client.clone()
    }

    async fn completion(
        &self,
        _: CompletionRequest,
    ) -> Result<CompletionResponse<Self::Response>, CompletionError> {
        Err(CompletionError::ProviderError(
            "native Rig adapter only supports the owned streaming route".into(),
        ))
    }

    async fn stream(
        &self,
        request: CompletionRequest,
    ) -> Result<StreamingCompletionResponse<Self::StreamingResponse>, CompletionError> {
        let body = request_body(request)?;
        let phase = std::mem::replace(
            &mut *self.flow.lock().expect("native search state"),
            Phase::Waiting,
        );
        let turn = match phase {
            Phase::First(history) => self.run.first(body, history).await,
            Phase::Answer(answer) => answer.complete(&self.run, body).await,
            _ => {
                return Err(CompletionError::ProviderError(
                    "unexpected native Rig completion turn".into(),
                ));
            }
        }
        .map_err(|error| CompletionError::ProviderError(error.to_string()))?;
        let mut chunks = Vec::new();
        if !turn.text.is_empty() {
            chunks.push(RawStreamingChoice::Message(turn.text));
        }
        if let Some(call) = turn.call {
            // Rig 0.41's pre-tool hook reads `call_id`, not `id` (its
            // `RawStreamingToolCall::new` leaves the former unset).
            chunks.push(RawStreamingChoice::ToolCall(
                RawStreamingToolCall::new(
                    call.id().to_owned(),
                    validation::HYBRID_NAME.into(),
                    call.arguments().clone(),
                )
                .with_call_id(call.id().to_owned()),
            ));
            *self.flow.lock().expect("native search state") = Phase::Offered(call);
        } else {
            *self.flow.lock().expect("native search state") = Phase::Finished;
        }
        chunks.push(RawStreamingChoice::FinalResponse(
            turn.usage
                .map(NativeUsage::from)
                .unwrap_or(NativeUsage(Usage::new())),
        ));
        Ok(StreamingCompletionResponse::stream(Box::pin(
            futures::stream::iter(chunks.into_iter().map(Ok)),
        )))
    }
}

fn request_body(request: CompletionRequest) -> Result<Value, CompletionError> {
    if !request.documents.is_empty() || request.output_schema.is_some() || request.model.is_some() {
        return Err(CompletionError::ProviderError(
            "unsupported native Rig completion options".into(),
        ));
    }
    let messages = normalize_messages(request.preamble.as_deref(), request.chat_history)?;
    let tools: Vec<_> = request
        .tools
        .into_iter()
        .map(|function| json!({"type":"function", "function":function}))
        .collect();
    let mut body = request
        .additional_params
        .and_then(|params| params.as_object().cloned())
        .unwrap_or_default();
    body.insert("messages".into(), json!(messages));
    body.insert("tools".into(), json!(tools));
    if let Some(temperature) = request.temperature {
        body.insert("temperature".into(), json!(temperature));
    }
    if let Some(max_tokens) = request.max_tokens {
        body.insert("max_completion_tokens".into(), json!(max_tokens));
    }
    Ok(Value::Object(body))
}

fn normalize_messages(
    preamble: Option<&str>,
    history: impl IntoIterator<Item = Message>,
) -> Result<Vec<Value>, CompletionError> {
    let mut messages: Vec<_> = preamble.map(openai::Message::system).into_iter().collect();
    for message in history {
        messages.extend(
            Vec::<openai::Message>::try_from(message)
                .map_err(|error| CompletionError::ResponseError(error.to_string()))?,
        );
    }
    // The pinned llama.cpp chat template expects plain text. Preserve the
    // exact single tool-result string and the provider's assistant call ID.
    messages
        .into_iter()
        .map(|message| {
            let mut message = serde_json::to_value(message)?;
            if let Some(parts) = message["content"].as_array() {
                let text = parts
                    .iter()
                    .map(|part| part["text"].as_str())
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| {
                        CompletionError::ResponseError(
                            "native Rig messages must be plain text".into(),
                        )
                    })?
                    .join("");
                message["content"] = json!(text);
            }
            Ok(message)
        })
        .collect()
}
