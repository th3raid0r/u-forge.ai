//! Single-owner staging for the cross-crate Rig adapter. Commands are requests,
//! not capabilities: only this driver can lend an exact framed native turn.

#[cfg(feature = "native-search-fixture")]
pub mod fixture;

use std::{future::Future, sync::Arc};

use anyhow::ensure;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::{
    StagedDirectChat,
    tool_call::{CompletedTurn, MAX_TOOL_RESULT_BYTES, SEARCH, SearchCall, Turn},
};
use crate::{
    KnowledgeGraph,
    lemonade::{
        ChatEventSink, ChatRunContext, ChatRunError, ChatRunHandle, ChatRunOutcome, ChatUsage,
        EmbeddedLemonade, ProviderFactory, SelectedModel, embedding::admitted::AdmittedEmbedding,
    },
    queue::{CancellationToken, InferenceError, InferenceResult},
    search::{HybridSearchConfig, SearchResponse},
};

/// The agent's registered decoder and presenter; neither can execute a tool
/// or access the session. Validation runs before allowing any loan.
#[derive(Clone, Copy)]
pub struct NativeSearchPolicy {
    pub validate: fn(&Value) -> anyhow::Result<HybridSearchConfig>,
    pub present: fn(SearchResponse) -> anyhow::Result<String>,
}

/// An isolated, qualified native chat route, never an ordinary Rig client.
/// Not wired into desktop startup or discovery.
#[derive(Clone)]
pub struct StagedNativeSearch {
    route: StagedDirectChat,
    standard: Option<AdmittedEmbedding>,
}

impl StagedNativeSearch {
    /// Prepare the existing owned native route. This staging constructor has
    /// no standard embedding companion; it cannot load one for the tool.
    pub async fn prepare(
        launcher: Arc<EmbeddedLemonade>,
        selected: &SelectedModel,
    ) -> anyhow::Result<Self> {
        ensure!(
            launcher.is_isolated(),
            "staged Rig requires a private isolated launch"
        );
        let route = ProviderFactory::prepare_llm(&launcher.connection(), selected, None)
            .staged_direct(launcher)
            .await?;
        ensure!(
            route.profile.key().load_options.ctx_size.is_some(),
            "staged Rig needs an explicit chat context"
        );
        Ok(Self {
            route,
            standard: None,
        })
    }

    pub fn model(&self) -> &str {
        self.route.profile.model()
    }

    pub fn context_tokens(&self) -> usize {
        self.route.profile.key().load_options.ctx_size.unwrap_or(0)
    }

    /// Run the logical agent and retained driver together. The driver drops
    /// its idle reservation (or drains its current wire exchange) when the
    /// logical side stops; it never requires Rig to consume any drain output.
    pub fn start<F, Fut>(
        self,
        graph: Arc<KnowledgeGraph>,
        policy: NativeSearchPolicy,
        cancellation: CancellationToken,
        logical: F,
    ) -> ChatRunHandle
    where
        F: FnOnce(NativeSearchRun, ChatEventSink) -> Fut + Send + 'static,
        Fut: Future<Output = ChatRunOutcome> + Send + 'static,
    {
        let token = cancellation.clone();
        ChatRunContext {
            gpu: None,
            profile: None,
            cancellation,
        }
        .start(move |sink, _| async move {
            let (tx, rx) = mpsc::channel(1);
            let logical = logical(NativeSearchRun { tx }, sink);
            tokio::pin!(logical);
            tokio::select! {
                biased;
                physical = self.drive(graph, policy, token, rx) => {
                    physical.map_err(|error| ChatRunError::Provider(error.to_string()))?;
                    logical.await
                }
                output = &mut logical => output,
            }
        })
    }

    async fn drive(
        self,
        graph: Arc<KnowledgeGraph>,
        policy: NativeSearchPolicy,
        token: CancellationToken,
        mut rx: mpsc::Receiver<Command>,
    ) -> InferenceResult<()> {
        // Do not acquire/activate before the logical completion budget hook.
        let Command::First(mut body, first) = next(&mut rx).await? else {
            return Err(rejected("expected initial native search turn"));
        };
        prepare_body(&mut body, self.model(), true)?;
        let route = self.route;
        let guard = route.runtime.lock_direct_profile(&token).await?;
        let (answer, final_reply) = route
            .serving
            .clone()
            .run_owned_exclusive(&token, move |session| {
                Box::pin(async move {
                    let _guard = guard;
                    route
                        .profile
                        .activate(&route.runtime, session, &route.trust, &route.client)
                        .await?;
                    let proof = session
                        .prepare(route.trust.bind_backend(&route.client, route.profile.key()))
                        .await?;
                    if first.is_closed() {
                        return Err(InferenceError::Cancelled);
                    }
                    let CompletedTurn { call, text, usage } = route
                        .framed_native_turn(session, proof.as_ref(), &body, Turn::RigSearch(policy))
                        .await?;
                    let call = call.ok_or_else(|| rejected("missing framed native search call"))?;
                    let (loan, awaited) = oneshot::channel::<oneshot::Sender<String>>();
                    first
                        .send(NativeTurn {
                            text: text.clone(),
                            usage,
                            call: Some(NativeCall {
                                id: call.id.clone(),
                                arguments: call.arguments.clone(),
                                loan,
                            }),
                        })
                        .map_err(|_| InferenceError::Cancelled)?;

                    let reply = session
                        .prepare(async { awaited.await.map_err(|_| InferenceError::Cancelled) })
                        .await?;
                    route
                        .revalidate_chat_resume(session, proof.as_ref())
                        .await?;
                    if reply.is_closed() {
                        return Err(InferenceError::Cancelled);
                    }
                    let result = route
                        .awaited_graph_search(
                            session,
                            &graph,
                            self.standard.as_ref(),
                            &call.query,
                            &call.config,
                        )
                        .await?;
                    let result = (policy.present)(result).map_err(InferenceError::provider)?;
                    if result.len() > MAX_TOOL_RESULT_BYTES {
                        return Err(rejected("native search result exceeds its wire bound"));
                    }
                    session.check_resumable()?;
                    reply
                        .send(result.clone())
                        .map_err(|_| InferenceError::Cancelled)?;

                    let Command::Answer(mut answer_body, reply) =
                        session.prepare(next(&mut rx)).await?
                    else {
                        return Err(rejected("expected a single native answer turn"));
                    };
                    prepare_body(&mut answer_body, route.profile.model(), false)?;
                    if answer_body["tools"] != body["tools"] {
                        return Err(rejected("native search tool definition changed"));
                    }
                    check_continuation(&answer_body, &call, &text, &result)?;
                    route
                        .revalidate_chat_resume(session, proof.as_ref())
                        .await?;
                    if reply.is_closed() {
                        return Err(InferenceError::Cancelled);
                    }
                    let answer = route
                        .framed_native_turn(session, proof.as_ref(), &answer_body, Turn::Answer)
                        .await?;
                    Ok((answer, reply))
                })
            })
            .await?;
        // Rig's final event is synthesized only after the retained driver has
        // settled physical execution and released the reservation.
        final_reply
            .send(NativeTurn {
                text: answer.text,
                usage: answer.usage,
                call: None,
            })
            .map_err(|_| InferenceError::Cancelled)
    }
}

fn rejected(message: &'static str) -> InferenceError {
    InferenceError::provider(message)
}

fn prepare_body(body: &mut Value, model: &str, first: bool) -> InferenceResult<()> {
    if !body["messages"].is_array()
        || !body["tools"].as_array().is_some_and(|tools| {
            tools.len() == 1
                && tools[0]["type"] == "function"
                && tools[0]["function"]["name"] == SEARCH
        })
    {
        return Err(rejected("unsupported native search request"));
    }
    body["model"] = json!(model);
    body["stream"] = json!(true);
    body["stream_options"] = json!({"include_usage":true});
    body["enable_thinking"] = json!(false);
    body["tool_choice"] = json!(if first { "required" } else { "none" });
    Ok(())
}

fn check_continuation(
    body: &Value,
    call: &SearchCall,
    text: &str,
    result: &str,
) -> InferenceResult<()> {
    let valid = (|| {
        let msgs = body["messages"].as_array()?;
        let [.., assistant, tool] = msgs.as_slice() else {
            return None;
        };
        let [echo] = assistant["tool_calls"].as_array()?.as_slice() else {
            return None;
        };
        let args: Value = serde_json::from_str(echo["function"]["arguments"].as_str()?).ok()?;
        Some(
            assistant["role"] == "assistant"
                && assistant["content"].as_str().unwrap_or("") == text
                && echo["id"] == call.id
                && echo["type"] == "function"
                && echo["function"]["name"] == SEARCH
                && args == call.arguments
                && tool["role"] == "tool"
                && tool["tool_call_id"] == call.id
                && tool["content"] == result,
        )
    })();
    if valid != Some(true) {
        return Err(rejected("uncorrelated native search continuation"));
    }
    Ok(())
}

pub struct NativeTurn {
    pub text: String,
    pub usage: Option<ChatUsage>,
    pub call: Option<NativeCall>,
}

/// Single-use, run-bound search offer. Only the physical driver creates it,
/// with the exact arguments it retains. The Rig hook and tool must correlate
/// their dispatch to those arguments before consuming this offer.
pub struct NativeCall {
    id: String,
    arguments: Value,
    loan: oneshot::Sender<oneshot::Sender<String>>,
}

impl NativeCall {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn arguments(&self) -> &Value {
        &self.arguments
    }

    pub async fn search(self) -> InferenceResult<String> {
        let (reply, result) = oneshot::channel();
        self.loan
            .send(reply)
            .map_err(|_| InferenceError::WorkerDropped)?;
        result.await.map_err(|_| InferenceError::WorkerDropped)
    }
}

/// Private rendezvous with one driver. Cloning cannot grant a search; only
/// the move-only offer from a proved first turn can ask the owner to lend.
#[derive(Clone)]
pub struct NativeSearchRun {
    tx: mpsc::Sender<Command>,
}

impl NativeSearchRun {
    pub async fn complete(&self, body: Value, first: bool) -> InferenceResult<NativeTurn> {
        self.send(|reply| {
            if first {
                Command::First(body, reply)
            } else {
                Command::Answer(body, reply)
            }
        })
        .await
    }

    async fn send<T>(
        &self,
        command: impl FnOnce(oneshot::Sender<T>) -> Command,
    ) -> InferenceResult<T> {
        let (reply, result) = oneshot::channel();
        self.tx
            .send(command(reply))
            .await
            .map_err(|_| InferenceError::WorkerDropped)?;
        result.await.map_err(|_| InferenceError::WorkerDropped)
    }
}

enum Command {
    First(Value, oneshot::Sender<NativeTurn>),
    Answer(Value, oneshot::Sender<NativeTurn>),
}

async fn next(rx: &mut mpsc::Receiver<Command>) -> InferenceResult<Command> {
    rx.recv().await.ok_or(InferenceError::Cancelled)
}
