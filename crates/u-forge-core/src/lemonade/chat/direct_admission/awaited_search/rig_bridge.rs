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
    tool_call::{
        CompletedTurn, MAX_TOOL_RESULT_BYTES, SEARCH, SearchCall, Turn, parse_search_arguments,
    },
};
use crate::{
    KnowledgeGraph,
    lemonade::{
        ChatEventSink, ChatRunContext, ChatRunError, ChatRunHandle, ChatRunOutcome, ChatUsage,
        embedding::admitted::AdmittedEmbedding, serving_admission::transport::PolicyDispatch,
    },
    queue::{CancellationToken, InferenceError, InferenceResult},
    routing_activation::PreparedRoute,
    search::{HybridSearchConfig, SearchResponse, SearchStageStatus},
};

#[cfg(feature = "native-search-fixture")]
use crate::lemonade::{EmbeddedLemonade, ProviderFactory, SelectedModel};

/// The agent's registered decoder and presenter; neither can execute a tool
/// or access the session. Validation runs before allowing any loan.
#[derive(Clone, Copy)]
pub struct NativeSearchPolicy {
    pub validate: fn(&Value) -> anyhow::Result<NativeSearchOptions>,
    pub present: fn(SearchResponse) -> anyhow::Result<String>,
}

/// Decoded tool options. Only the native owner can set candidate ceilings.
pub struct NativeSearchOptions {
    pub limit: usize,
    pub alpha: f32,
    pub rerank: bool,
}

impl NativeSearchOptions {
    pub(super) fn bounded_config(self) -> anyhow::Result<HybridSearchConfig> {
        const MAX_RESULTS: usize = 8;
        const FTS_CANDIDATES: usize = 20;
        const SEMANTIC_CANDIDATES: usize = 20;
        ensure!(
            self.limit <= MAX_RESULTS,
            "staged native search supports at most eight results"
        );
        ensure!(
            (0.0..=1.0).contains(&self.alpha),
            "invalid native search blend"
        );
        Ok(HybridSearchConfig {
            limit: self.limit,
            alpha: self.alpha,
            rerank: self.rerank,
            fts_limit: FTS_CANDIDATES,
            semantic_limit: SEMANTIC_CANDIDATES,
            ..Default::default()
        })
    }
}

/// One isolated, qualified native search, never an ordinary Rig client.
/// A desktop preparation owns a revocable claim on the existing CPU route.
pub struct StagedNativeSearch {
    route: StagedDirectChat,
    standard: Option<AdmittedEmbedding>,
    owned: Option<(PreparedRoute, CancellationToken)>,
}

impl StagedNativeSearch {
    /// Prepare the existing owned native route. This staging constructor has
    /// no standard embedding companion; it cannot load one for the tool.
    #[cfg(feature = "native-search-fixture")]
    pub(in crate::lemonade) async fn prepare(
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
            owned: None,
        })
    }

    pub(in crate::lemonade) fn for_active_cpu(
        route: StagedDirectChat,
        prepared: PreparedRoute,
        retirement: CancellationToken,
    ) -> Self {
        Self {
            route,
            standard: None,
            owned: Some((prepared, retirement)),
        }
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
        let retirement = self.owned.as_ref().map(|(_, token)| token.clone());
        ChatRunContext {
            gpu: None,
            profile: None,
            cancellation,
        }
        .start(move |sink, _| async move {
            let (tx, rx) = mpsc::channel(1);
            let run = Arc::new(());
            let logical = logical(
                NativeSearchRun {
                    tx,
                    run: run.clone(),
                },
                sink,
            );
            tokio::pin!(logical);
            tokio::select! {
                biased;
                _ = async {
                    match retirement {
                        Some(retirement) => retirement.cancelled().await,
                        None => std::future::pending().await,
                    }
                } => {
                    token.cancel();
                    Err(ChatRunError::Interrupted(token.error()))
                }
                output = async {
                    tokio::select! {
                        biased;
                        physical = self.drive(graph, policy, token.clone(), rx, run) => {
                            physical.map_err(|error| ChatRunError::Provider(error.to_string()))?;
                            logical.await
                        }
                        output = &mut logical => output,
                    }
                } => output,
            }
        })
    }

    async fn drive(
        self,
        graph: Arc<KnowledgeGraph>,
        policy: NativeSearchPolicy,
        token: CancellationToken,
        mut rx: mpsc::Receiver<FirstRequest>,
        run: Arc<()>,
    ) -> InferenceResult<()> {
        // Close the only public rendezvous before activation. No request can
        // be queued here for a later turn, even by a clone of the run handle.
        let FirstRequest {
            turn:
                TurnRequest {
                    mut body,
                    reply: first,
                },
            history,
        } = rx.recv().await.ok_or(InferenceError::Cancelled)?;
        drop(rx);
        prepare_body(&mut body, self.model(), true)?;
        let messages = body["messages"].as_array().expect("prepared messages");
        if history.last().is_none_or(|prompt| prompt["role"] != "user")
            || messages.last() != history.last()
            || !matches_fitted_history(messages, &history)
        {
            return Err(rejected("uncorrelated initial native search history"));
        }
        let route = self.route;
        let dispatch = self.owned.map(|(prepared, _)| PolicyDispatch {
            prepared,
            target_id: route.profile.model().to_owned(),
            generation: route.generation,
        });
        let active_cpu = dispatch.is_some();
        let guard = route.runtime.lock_direct_profile(&token).await?;
        let (answer, final_reply) = route
            .serving
            .clone()
            .run_owned_exclusive_with_policy(&token, dispatch, move |session| {
                Box::pin(async move {
                    let _guard = guard;
                    if active_cpu {
                        // The desktop already published this exact profile.
                        // A search may verify it, but must not load or switch it.
                        session
                            .prepare(route.profile.verify_resident(
                                &route.trust,
                                &route.client,
                                None,
                            ))
                            .await?;
                    } else {
                        route
                            .profile
                            .activate(&route.runtime, session, &route.trust, &route.client)
                            .await?;
                    }
                    let proof = session
                        .prepare(route.trust.bind_backend(&route.client, route.profile.key()))
                        .await?;
                    if first.is_closed() {
                        return Err(InferenceError::Cancelled);
                    }
                    let CompletedTurn { call, text, usage } = route
                        .framed_native_turn(
                            session,
                            proof.as_ref(),
                            &body,
                            Turn::RigSearch {
                                policy,
                                keyword_only: active_cpu,
                            },
                        )
                        .await?;
                    let call = call.ok_or_else(|| {
                        rejected("unsupported native search turn: missing framed search call")
                    })?;
                    let (loan, awaited) =
                        oneshot::channel::<oneshot::Sender<(String, NativeAnswer)>>();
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
                    if active_cpu && result.outcomes.fts.status != SearchStageStatus::Applied {
                        return Err(rejected(
                            "native CPU search could not complete keyword retrieval",
                        ));
                    }
                    let result = (policy.present)(result).map_err(InferenceError::provider)?;
                    if result.len() > MAX_TOOL_RESULT_BYTES {
                        return Err(rejected("native search result exceeds its wire bound"));
                    }
                    session.check_resumable()?;
                    // Mint the answer channel only with this completed result.
                    // Its sender never exists on a cloneable run handle.
                    let (tx, answer) = oneshot::channel();
                    reply
                        .send((result.clone(), NativeAnswer { tx, run }))
                        .map_err(|_| InferenceError::Cancelled)?;

                    let TurnRequest {
                        body: mut answer_body,
                        reply,
                    } = session
                        .prepare(async { answer.await.map_err(|_| InferenceError::Cancelled) })
                        .await?;
                    prepare_body(&mut answer_body, route.profile.model(), false)?;
                    if answer_body["tools"] != body["tools"] {
                        return Err(rejected("native search tool definition changed"));
                    }
                    check_continuation(&answer_body, &history, &call, &text, &result)?;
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

fn matches_fitted_history(messages: &[Value], history: &[Value]) -> bool {
    // Rig can independently refit the system preamble and trim the oldest
    // conversation messages on either turn, but it cannot rewrite history.
    history.ends_with(messages)
        || messages.split_first().is_some_and(|(system, rest)| {
            system["role"] == "system"
                && system["content"].is_string()
                && system.as_object().is_some_and(|fields| fields.len() == 2)
                && history.ends_with(rest)
        })
}

fn check_continuation(
    body: &Value,
    history: &[Value],
    call: &SearchCall,
    text: &str,
    result: &str,
) -> InferenceResult<()> {
    let valid = (|| {
        let msgs = body["messages"].as_array()?;
        let [prior @ .., assistant, tool] = msgs.as_slice() else {
            return None;
        };
        let mut assistant = assistant.clone();
        let fields = assistant.as_object_mut()?;
        if text.is_empty() && fields.get("content").is_none_or(Value::is_null) {
            fields.insert("content".into(), json!(""));
        }
        let args = assistant.pointer_mut("/tool_calls/0/function/arguments")?;
        *args = parse_search_arguments(args.as_str()?).ok()?;
        Some(
            matches_fitted_history(prior, history)
                && assistant
                    == json!({"role":"assistant", "content":text, "tool_calls":[{
                        "id":call.id, "type":"function", "function":{"name":SEARCH, "arguments":call.arguments}
                    }]})
                && *tool == json!({"role":"tool", "tool_call_id":call.id, "content":result}),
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
    loan: oneshot::Sender<oneshot::Sender<(String, NativeAnswer)>>,
}

impl NativeCall {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn arguments(&self) -> &Value {
        &self.arguments
    }

    pub async fn search(self) -> InferenceResult<(String, NativeAnswer)> {
        let (reply, result) = oneshot::channel();
        self.loan
            .send(reply)
            .map_err(|_| InferenceError::WorkerDropped)?;
        result.await.map_err(|_| InferenceError::WorkerDropped)
    }
}

/// Move-only continuation issued alongside the exact owned search result.
/// Dropping it releases the idle reservation; matching visible bytes alone
/// cannot submit an answer or transfer authority to another run.
pub struct NativeAnswer {
    tx: oneshot::Sender<TurnRequest>,
    run: Arc<()>,
}

impl NativeAnswer {
    pub async fn complete(self, run: &NativeSearchRun, body: Value) -> InferenceResult<NativeTurn> {
        if !Arc::ptr_eq(&self.run, &run.run) {
            return Err(rejected(
                "native answer capability belongs to a different run",
            ));
        }
        let (reply, result) = oneshot::channel();
        self.tx
            .send(TurnRequest { body, reply })
            .map_err(|_| InferenceError::WorkerDropped)?;
        result.await.map_err(|_| InferenceError::WorkerDropped)
    }
}

/// Initial rendezvous with one driver. Cloning grants neither a search nor
/// an answer, and the driver closes this channel before sending the first turn.
#[derive(Clone)]
pub struct NativeSearchRun {
    tx: mpsc::Sender<FirstRequest>,
    run: Arc<()>,
}

impl NativeSearchRun {
    /// `history` is the normalized original conversation, with the user prompt
    /// and without Rig's fitted preamble. Each turn can fit its own suffix.
    pub async fn first(&self, body: Value, history: Vec<Value>) -> InferenceResult<NativeTurn> {
        let (reply, result) = oneshot::channel();
        self.tx
            .send(FirstRequest {
                turn: TurnRequest { body, reply },
                history,
            })
            .await
            .map_err(|_| InferenceError::WorkerDropped)?;
        result.await.map_err(|_| InferenceError::WorkerDropped)
    }
}

struct FirstRequest {
    turn: TurnRequest,
    history: Vec<Value>,
}

struct TurnRequest {
    body: Value,
    reply: oneshot::Sender<NativeTurn>,
}
