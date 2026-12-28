//! Only the staged native CPU route reaches this agent. The normal provider
//! is never constructed as a completion model or used as a fallback here.

#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex};

use anyhow::ensure;
use rig::{
    AgentBuilder,
    agent::{AgentHook, DispatchAction, DispatchEvent, HookContext, StepEventKind},
    http_client as http,
    providers::openai::OpenAIConfig,
    tool::{Tool, ToolContext, ToolOutput},
};

use serde_json::{Value, json};
use u_forge_core::{
    AssistantMode, KnowledgeGraph,
    lemonade::{
        ChatRunError, ChatRunHandle, NativeAnswer, NativeCall, NativeSearchOptions,
        NativeSearchPolicy, NativeSearchRun, StagedNativeSearch,
    },
    search::SearchResponse,
};

use crate::{
    GraphAgent,
    budget::{ContextHook, compose_preamble, estimate_tool_definitions},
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
        ensure!(
            params.assistant_mode != AssistantMode::Code,
            "Native search does not support Code mode"
        );
        params.budget.context_tokens = params.budget.context_tokens.min(route.context_tokens());
        let spec = validation::find(validation::HYBRID_NAME).expect("registered hybrid search");
        let definitions = [json!({"type":"function", "function":spec.definition()}).to_string()];
        let generation = *params.max_tokens.get_or_insert(256);
        let budget = ContextHook::new(
            &params,
            graph.ontology(),
            compose_preamble(
                &system_prompt,
                "Use search_hybrid once to look up relevant facts, then answer from the result.",
                "",
            ),
            &request.prompt,
            estimate_tool_definitions(&definitions),
        );
        let history = rig_history(&request.history);
        let mut original: Vec<_> = request
            .history
            .iter()
            .map(|m| {
                let role = match m.role.as_str() {
                    "assistant" | "system" => m.role.as_str(),
                    _ => "user",
                };
                json!({"role":role,"content":m.content})
            })
            .collect();
        original.push(json!({"role":"user","content":request.prompt}));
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
                let mut builder = AgentBuilder::new(
                    OpenAIConfig::new("unused")
                        .connect(stage.clone())
                        .chat(request.model_id),
                )
                .preamble(budget.base_preamble())
                .add_hook(budget.clone())
                .add_hook(stage)
                .tool(NativeTool(flow.clone()))
                .max_tokens(generation);
                if let Some(temp) = params.temperature {
                    builder = builder.temperature(temp);
                }
                if let Some(additional) = Self::build_additional_params(&params) {
                    builder = builder.additional_params(additional);
                }
                let agent = builder.build();
                let stream = agent
                    .prompt(request.prompt)
                    .history(history)
                    .max_turns(params.max_tool_turns.min(2))
                    .stream();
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
        event == StepEventKind::ToolDispatch
    }

    async fn on_dispatch(&self, _: &HookContext, event: DispatchEvent<'_>) -> DispatchAction {
        let Some(name) = event.tool_name() else {
            return DispatchAction::proceed();
        };
        let mut phase = self.flow.lock().expect("native search state");
        let Phase::Offered(call) = std::mem::replace(&mut *phase, Phase::Waiting) else {
            return DispatchAction::stop("native Rig search is single-use");
        };
        if name != validation::HYBRID_NAME
            || event.call_id.map(|id| id.wire()).as_deref() != Some(call.id())
            || serde_json::from_str::<Value>(event.tool_args().unwrap_or_default())
                .ok()
                .as_ref()
                != Some(call.arguments())
        {
            return DispatchAction::stop("uncorrelated native Rig tool call");
        }
        *phase = Phase::Armed(call);
        DispatchAction::proceed()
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

// The native owner returns only settled, validated turns, not raw provider
// bytes. Feed them back through the same Rig chat codec without a second
// network client or a second implementation of completion and tool pairing.
impl http::HttpClientExt for Stage {
    fn send(
        &self,
        req: http::Request<http::RequestBody>,
    ) -> impl Future<Output = http::Result<http::Response<http::BoxedStream>>> + Send + 'static
    {
        let stage = self.clone();
        async move {
            let mut body = crate::stream::http::chat_body(req)
                .map_err(|e| http::Error::Permanent(e.into()))?;
            // Rig encodes consecutive user messages as separate parts of
            // one message. The native owner checks whole retained turns and
            // llama.cpp needs plain strings. Preserve each boundary.
            let messages = body["messages"]
                .as_array_mut()
                .ok_or_else(|| http::Error::Permanent("missing messages".into()))?;
            let mut plain = Vec::with_capacity(messages.len());
            for mut message in messages.drain(..) {
                if let Value::Array(parts) = &mut message["content"] {
                    let parts = std::mem::take(parts);
                    if parts.is_empty() || (parts.len() != 1 && message["role"] != "user") {
                        return Err(http::Error::Permanent(
                            "unexpected native multipart message".into(),
                        ));
                    }
                    for part in parts {
                        let text = part["text"]
                            .as_str()
                            .filter(|_| part["type"] == "text")
                            .ok_or_else(|| {
                                http::Error::Permanent("native search requires plain text".into())
                            })?;
                        let mut single = message.clone();
                        single["content"] = json!(text);
                        plain.push(single);
                    }
                } else {
                    plain.push(message);
                }
            }
            *messages = plain;
            let model = body["model"].clone();
            let phase = std::mem::replace(
                &mut *stage.flow.lock().expect("native search state"),
                Phase::Waiting,
            );
            let turn = match phase {
                Phase::First(history) => stage.run.first(body, history).await,
                Phase::Answer(answer) => answer.complete(&stage.run, body).await,
                _ => return Err(http::Error::Permanent("unexpected native turn".into())),
            }
            .map_err(|e| http::Error::Permanent(e.into()))?;
            let mut delta = json!({"role":"assistant","content":turn.text});
            let finish = if let Some(call) = turn.call {
                delta["tool_calls"] = json!([{"index":0,"id":call.id(),"type":"function","function":{"name":validation::HYBRID_NAME,"arguments":call.arguments().to_string()}}]);
                *stage.flow.lock().expect("native search state") = Phase::Offered(call);
                "tool_calls"
            } else {
                *stage.flow.lock().expect("native search state") = Phase::Finished;
                "stop"
            };
            let usage = turn.usage.map(|u| {
                json!({
                    "prompt_tokens": u.prompt_tokens, "completion_tokens": u.completion_tokens,
                    "total_tokens": u.total_tokens,
                })
            });
            let chunk = json!({
                "id":"native", "object":"chat.completion.chunk", "created":0, "model":model,
                "choices":[{"index":0,"delta":delta,"finish_reason":finish}], "usage":usage,
            });
            let bytes = http::Bytes::from(format!("data: {chunk}\n\ndata: [DONE]\n\n"));
            Ok(http::Response::builder()
                .header("content-type", "text/event-stream")
                .body(Box::pin(futures::stream::once(async { Ok(bytes) })) as http::BoxedStream)?)
        }
    }
}
