//! Chat / LLM provider via Lemonade Server.
//!
//! Lemonade's `/chat/completions` endpoint is *almost* OpenAI-compatible, but
//! deviates at the thinking/reasoning parameter: OpenAI uses a `reasoning` object
//! or `reasoning_effort` string, while Lemonade uses a flat `enable_thinking: bool`
//! field in the request body.  Because `async-openai`'s typed builder cannot inject
//! arbitrary fields, this module hand-rolls both the request struct and the SSE
//! stream parser using `reqwest` directly (via [`LemonadeHttpClient::post_stream`]).
//!
//! All other Lemonade endpoints (embeddings, TTS, STT) remain on `async-openai`.

use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::chat_run::{ChatRunContext, ChatRunError, ChatRunHandle, WeakChatEventSink};
use super::client::{LemonadeConnection, LemonadeHttpClient};
use super::gpu_manager::GpuResourceManager;
use super::runtime::LemonadeRuntimeLease;
use super::serving_admission::{
    ServingAdmission,
    transport::{OnWire, ServiceSession},
};
use crate::queue::CancellationToken;

// This adapter cannot be enabled alongside other live paths that bypass fabric admission.
#[allow(dead_code)]
#[cfg(target_os = "linux")]
pub(super) mod direct_admission;

mod agent_turn;
pub use agent_turn::AgentChat;

// ── Wire types ────────────────────────────────────────────────────────────────

/// Serialised body sent to `POST /chat/completions`.
#[derive(Serialize)]
struct LemonadeChatReq<'a> {
    model: &'a str,
    messages: &'a [ChatMessage],
    max_completion_tokens: u32,
    temperature: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_k: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frequency_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    presence_penalty: Option<f32>,
    /// Lemonade's current wire name is `repeat_penalty`.
    #[serde(skip_serializing_if = "Option::is_none")]
    repeat_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop: Option<&'a [String]>,
    /// Lemonade-specific field — absent when `None` (uses model default).
    #[serde(skip_serializing_if = "Option::is_none")]
    enable_thinking: Option<bool>,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<StreamOptions>,
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

/// Minimal streaming chunk shape — only the fields we need.
#[derive(Deserialize)]
struct StreamChunk {
    #[serde(default)]
    choices: Vec<StreamChoice>,
    #[serde(default)]
    usage: Option<ChatUsage>,
    #[serde(default)]
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct StreamChoice {
    #[serde(default)]
    delta: StreamDelta,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Default, Deserialize)]
struct StreamDelta {
    #[serde(default)]
    content: Option<String>,
    /// Reasoning/thinking tokens — present when `enable_thinking: true` is set.
    /// Carried in `reasoning_content` per the Lemonade SSE wire format.
    #[serde(default)]
    reasoning_content: Option<String>,
    tool_calls: Option<Vec<ToolCallDelta>>,
}

// Rig owns tool assembly and validation. Observe only generated fragments,
// not role, index, tool IDs or empty function placeholders.
#[derive(Deserialize)]
struct ToolCallDelta {
    function: Option<FunctionDelta>,
}

#[derive(Deserialize)]
struct FunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

impl ToolCallDelta {
    fn has_output(&self) -> bool {
        self.function.as_ref().is_some_and(|function| {
            function.name.as_ref().is_some_and(|name| !name.is_empty())
                || function
                    .arguments
                    .as_ref()
                    .is_some_and(|args| !args.is_empty())
        })
    }
}

// ── Public stream token type ──────────────────────────────────────────────────

/// A single token yielded by [`LemonadeChatProvider::complete_stream`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamToken {
    /// Normal assistant response text.
    Content(String),
    /// Chain-of-thought reasoning token (only present when `enable_thinking` is active).
    Thinking(String),
    /// Terminal reason returned for a choice (for example `stop` or `length`).
    FinishReason(String),
    /// Usage accounting returned by the final streaming event.
    Usage(ChatUsage),
}

/// Transport-neutral events consumed above direct HTTP and Rig adapters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatEvent {
    ReasoningDelta(String),
    TextDelta(String),
    ToolCallStart {
        internal_id: String,
        name: String,
        args_display: String,
    },
    ToolResult {
        internal_id: String,
        content: String,
    },
    Usage(ChatUsage),
    /// Safe, aggregate accounting for one complete agent request.
    AgentDiagnostics(AgentBudgetDiagnostics),
}

/// Non-sensitive aggregate token and turn accounting for one agent request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentBudgetDiagnostics {
    pub model_calls: usize,
    pub request_tokens: usize,
    pub assistant_output_tokens: usize,
    pub tool_argument_tokens: usize,
    pub tool_output_tokens: usize,
    pub estimation_fallback: bool,
}

// ── Public types ──────────────────────────────────────────────────────────────

/// A single message in a chat conversation, following the OpenAI `messages` format.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    /// `"system"`, `"user"`, or `"assistant"`.
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".into(),
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".into(),
            content: content.into(),
        }
    }
}

/// Full response from `POST /api/v1/chat/completions`.
#[derive(Debug, Clone, Deserialize)]
pub struct ChatCompletionResponse {
    pub id: String,
    pub choices: Vec<ChatChoice>,
    pub usage: Option<ChatUsage>,
}

/// A single completion choice.
#[derive(Debug, Clone, Deserialize)]
pub struct ChatChoice {
    pub message: ChatMessage,
    pub finish_reason: Option<String>,
}

/// Token usage reported by the model.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ChatUsage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub total_tokens: u32,
}

impl ChatCompletionResponse {
    /// Return the text content of the first choice, if any.
    pub fn first_content(&self) -> Option<&str> {
        self.choices.first().map(|c| c.message.content.as_str())
    }
}

/// Configuration for a single chat request, allowing per-call overrides.
#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub messages: Vec<ChatMessage>,
    /// Overrides `LemonadeChatProvider::default_max_tokens`.
    pub max_tokens: Option<u32>,
    /// Overrides `LemonadeChatProvider::default_temperature`.
    pub temperature: Option<f32>,
    /// Optional sampling controls shared by direct and agent chat adapters.
    pub top_p: Option<f32>,
    pub top_k: Option<u32>,
    pub min_p: Option<f32>,
    pub frequency_penalty: Option<f32>,
    pub presence_penalty: Option<f32>,
    pub repetition_penalty: Option<f32>,
    pub seed: Option<u64>,
    pub stop: Option<Vec<String>>,
    /// Overrides the model id set on the provider (e.g. `"GLM-4.7-Flash-GGUF"`).
    pub model: Option<String>,
    /// When `Some(true)`, sends `enable_thinking: true` in the request body, activating
    /// Lemonade's chain-of-thought reasoning.  `None` omits the field (model default).
    pub enable_thinking: Option<bool>,
}

impl ChatRequest {
    pub fn new(messages: Vec<ChatMessage>) -> Self {
        Self {
            messages,
            max_tokens: None,
            temperature: None,
            top_p: None,
            top_k: None,
            min_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            repetition_penalty: None,
            seed: None,
            stop: None,
            model: None,
            enable_thinking: None,
        }
    }

    pub fn with_max_tokens(mut self, n: u32) -> Self {
        self.max_tokens = Some(n);
        self
    }

    pub fn with_temperature(mut self, t: f32) -> Self {
        self.temperature = Some(t);
        self
    }

    /// Apply all configured sampling controls as one coherent request profile.
    pub fn with_sampling(mut self, sampling: &crate::config::ChatDeviceConfig) -> Self {
        self.temperature = sampling.temperature;
        self.top_p = sampling.top_p;
        self.top_k = sampling.top_k;
        self.min_p = sampling.min_p;
        self.frequency_penalty = sampling.frequency_penalty;
        self.presence_penalty = sampling.presence_penalty;
        self.repetition_penalty = sampling.repetition_penalty;
        self.seed = sampling.seed;
        self.stop.clone_from(&sampling.stop);
        self
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Enable or disable Lemonade's chain-of-thought reasoning for this request.
    ///
    /// Serialises to `enable_thinking: bool` in the request body — Lemonade's
    /// deviation from the OpenAI `reasoning`/`reasoning_effort` convention.
    pub fn with_thinking(mut self, enabled: bool) -> Self {
        self.enable_thinking = Some(enabled);
        self
    }
}

// ── LemonadeChatProvider ──────────────────────────────────────────────────────

/// Chat / LLM via `GLM-4.7-Flash-GGUF` (or another configured GPU model).
///
/// Requests are **queued** if STT or another LLM is currently using the GPU.
/// See [`GpuResourceManager`] for the full policy description.
#[derive(Debug, Clone)]
pub struct LemonadeChatProvider {
    client: LemonadeHttpClient,
    serving: ServingAdmission,
    /// The model id sent to the API (e.g. `"GLM-4.7-Flash-GGUF"`).
    pub model: String,
    /// Shared GPU resource manager — also held by [`LemonadeSttProvider`](super::LemonadeSttProvider).
    ///
    /// `None` when the provider targets the AMD NPU (FLM models), which runs on
    /// dedicated silicon with no GPU resource contention.  When `Some`, the GPU
    /// lock is acquired before every inference request via
    /// [`GpuResourceManager::begin_llm`].
    pub gpu: Option<Arc<GpuResourceManager>>,
    /// Default token limit used when no per-request override is given.
    pub default_max_tokens: u32,
    /// Default sampling temperature used when no per-request override is given.
    pub default_temperature: f32,
}

impl LemonadeChatProvider {
    /// Construct with an explicit base URL, model id, and optional GPU manager.
    pub fn new(base_url: &str, model: &str, gpu: Option<Arc<GpuResourceManager>>) -> Self {
        let connection = Arc::new(LemonadeConnection::external(base_url).unwrap_or_else(|_| {
            LemonadeConnection::external("http://127.0.0.1:1/v1")
                .expect("static fallback Lemonade URL is valid")
        }));
        Self::from_connection(connection, model, gpu)
    }

    pub fn from_connection(
        connection: Arc<LemonadeConnection>,
        model: &str,
        gpu: Option<Arc<GpuResourceManager>>,
    ) -> Self {
        Self {
            serving: connection.serving_admission(),
            client: LemonadeHttpClient::from_connection(connection),
            model: model.to_string(),
            gpu,
            default_max_tokens: 2048,
            default_temperature: 0.7,
        }
    }

    /// Construct for NPU use — no GPU resource manager needed.
    pub fn new_npu(base_url: &str, model: &str) -> Self {
        Self::new(base_url, model, None)
    }

    /// Override the default max tokens ceiling.
    pub fn with_max_tokens(mut self, n: u32) -> Self {
        self.default_max_tokens = n;
        self
    }

    /// Override the default sampling temperature.
    pub fn with_temperature(mut self, t: f32) -> Self {
        self.default_temperature = t;
        self
    }

    /// Send a full `ChatRequest`, queuing if the GPU is busy.
    pub async fn complete(&self, req: ChatRequest) -> Result<ChatCompletionResponse> {
        self.complete_admitted(req, None).await
    }

    async fn complete_admitted(
        &self,
        req: ChatRequest,
        session: Option<&ServiceSession>,
    ) -> Result<ChatCompletionResponse> {
        let cancellation = CancellationToken::new();
        let session = self.generation(session, &cancellation).await?;
        let _guard = match &self.gpu {
            Some(gpu) => Some(gpu.begin_llm().await),
            None => None,
        };
        let provider = self.clone();
        Ok(session
            .request(&cancellation, move |_| async move {
                provider.complete_response(req).await
            })
            .await?)
    }

    async fn generation(
        &self,
        session: Option<&ServiceSession>,
        cancellation: &CancellationToken,
    ) -> Result<ServiceSession> {
        match session {
            Some(session) => Ok(session.clone()),
            None => Ok(ServiceSession::generation(&self.serving, cancellation).await?),
        }
    }

    async fn complete_response(&self, req: ChatRequest) -> Result<ChatCompletionResponse> {
        let start = std::time::Instant::now();
        let max_tokens = req.max_tokens.unwrap_or(self.default_max_tokens);
        let temperature = req.temperature.unwrap_or(self.default_temperature);
        let model = req.model.as_deref().unwrap_or(&self.model);

        let body = LemonadeChatReq {
            model,
            messages: &req.messages,
            max_completion_tokens: max_tokens,
            temperature,
            top_p: req.top_p,
            top_k: req.top_k,
            min_p: req.min_p,
            frequency_penalty: req.frequency_penalty,
            presence_penalty: req.presence_penalty,
            repeat_penalty: req.repetition_penalty,
            seed: req.seed,
            stop: req.stop.as_deref(),
            enable_thinking: req.enable_thinking,
            stream: false,
            stream_options: None,
        };

        let resp: ChatCompletionResponse = self
            .client
            .post_json("/chat/completions", &body)
            .await
            .context("Chat HTTP request failed")?;

        tracing::debug!(
            model         = %model,
            n_messages    = req.messages.len(),
            finish_reason = ?resp.choices.first().and_then(|c| c.finish_reason.as_ref()),
            total_tokens  = ?resp.usage.as_ref().map(|u| u.total_tokens),
            duration_ms   = start.elapsed().as_millis(),
            "Chat completion finished"
        );

        anyhow::ensure!(
            resp.choices.first().is_some_and(|choice| choice
                .finish_reason
                .as_deref()
                .is_some_and(|reason| !reason.is_empty())),
            "Lemonade returned no final chat choice"
        );
        Ok(resp)
    }

    /// Complete while retaining an acquired runtime lease through the full
    /// non-streaming response.
    pub async fn complete_with_lease(
        &self,
        req: ChatRequest,
        lease: LemonadeRuntimeLease,
    ) -> Result<ChatCompletionResponse> {
        self.complete_admitted(req, Some(&lease.session)).await
    }

    /// Send a streaming `ChatRequest`; returns an mpsc receiver that yields
    /// [`StreamToken`]s as the model generates them.
    ///
    /// Spawns an internal Tokio task that holds the GPU lock and drives the
    /// SSE stream.  The task exits (and the lock is released) when the stream
    /// is exhausted, the receiver is dropped, or the first error occurs.
    ///
    /// # SSE parsing
    ///
    /// Lemonade follows the standard OpenAI SSE wire format:
    /// `data: {…json…}\n\n` lines until `data: [DONE]\n\n`.
    /// Non-`data:` lines (`event:`, `id:`, blank) are silently skipped.
    ///
    /// When `enable_thinking` is active, the model may emit `reasoning_content`
    /// deltas alongside (or before) normal `content` deltas; these are surfaced
    /// as [`StreamToken::Thinking`] items.
    pub fn complete_stream(&self, req: ChatRequest) -> mpsc::Receiver<Result<StreamToken>> {
        self.complete_stream_inner(req, None, crate::queue::CancellationToken::new())
    }

    pub fn complete_stream_with_cancellation(
        &self,
        req: ChatRequest,
        cancellation: crate::queue::CancellationToken,
    ) -> mpsc::Receiver<Result<StreamToken>> {
        self.complete_stream_inner(req, None, cancellation)
    }

    /// Stream while retaining an acquired runtime lease until completion,
    /// cancellation, timeout, or protocol error.
    pub fn complete_stream_with_lease(
        &self,
        req: ChatRequest,
        lease: LemonadeRuntimeLease,
    ) -> mpsc::Receiver<Result<StreamToken>> {
        self.complete_stream_inner(req, Some(lease), crate::queue::CancellationToken::new())
    }

    /// Stream with a queue-owned token that interrupts GPU acquisition, HTTP
    /// startup, first-token wait, and established stream reads.
    pub fn complete_stream_with_lease_and_cancellation(
        &self,
        req: ChatRequest,
        lease: LemonadeRuntimeLease,
        cancellation: crate::queue::CancellationToken,
    ) -> mpsc::Receiver<Result<StreamToken>> {
        self.complete_stream_inner(req, Some(lease), cancellation)
    }

    fn complete_stream_inner(
        &self,
        req: ChatRequest,
        lease: Option<LemonadeRuntimeLease>,
        cancellation: crate::queue::CancellationToken,
    ) -> mpsc::Receiver<Result<StreamToken>> {
        let (tx, rx) = mpsc::channel(64);
        let provider = self.clone();

        tokio::spawn(async move {
            let publisher = StreamPublisher::Queue(tx.downgrade(), cancellation.clone());
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => (),
                _ = tx.closed() => (),
                _ = async {
                    let session = lease.as_ref().map(|lease| &lease.session);
                    if let Err(error) = provider.drive_stream(req, session, &cancellation, publisher).await
                        && let Ok(slot) = tx.reserve().await
                        && let Ok(_publish) = cancellation.dispatch_permit()
                    {
                        slot.send(Err(error));
                    }
                } => (),
            }
        });
        rx
    }

    /// Direct chat uses the same ordered events and joined completion as Rig,
    /// without routing either producer through the other's protocol.
    pub fn start_run(&self, req: ChatRequest, context: ChatRunContext) -> ChatRunHandle {
        let mut provider = self.clone();
        let cancellation = context.cancellation.clone();
        context.start(move |sink, gpu| async move {
            provider.gpu = gpu;
            let session = sink.session.clone();
            provider
                .drive_stream(
                    req,
                    session.as_ref(),
                    &cancellation,
                    StreamPublisher::Direct(sink.downgrade()),
                )
                .await
                .map_err(|e| ChatRunError::Provider(format!("{e:#}")))?;
            Ok(None)
        })
    }

    async fn drive_stream(
        &self,
        req: ChatRequest,
        session: Option<&ServiceSession>,
        cancellation: &CancellationToken,
        publisher: StreamPublisher,
    ) -> Result<()> {
        let session = self.generation(session, cancellation).await?;
        let _guard = match &self.gpu {
            Some(gpu) => Some(gpu.begin_llm().await),
            None => None,
        };
        let provider = self.clone();
        session
            .request(cancellation, move |wire| async move {
                let body = provider.stream_body(&req);
                stream_response(&provider.client, &body, publisher, wire).await
            })
            .await?;
        Ok(())
    }

    fn stream_body<'a>(&'a self, req: &'a ChatRequest) -> LemonadeChatReq<'a> {
        LemonadeChatReq {
            model: req.model.as_deref().unwrap_or(&self.model),
            messages: &req.messages,
            max_completion_tokens: req.max_tokens.unwrap_or(self.default_max_tokens),
            temperature: req.temperature.unwrap_or(self.default_temperature),
            top_p: req.top_p,
            top_k: req.top_k,
            min_p: req.min_p,
            frequency_penalty: req.frequency_penalty,
            presence_penalty: req.presence_penalty,
            repeat_penalty: req.repetition_penalty,
            seed: req.seed,
            stop: req.stop.as_deref(),
            enable_thinking: req.enable_thinking,
            stream: true,
            // FastFlowLM no longer sends streaming usage unless requested.
            stream_options: Some(StreamOptions {
                include_usage: true,
            }),
        }
    }

    /// Send a list of messages with provider defaults, queuing if GPU is busy.
    pub async fn chat(&self, messages: Vec<ChatMessage>) -> Result<ChatCompletionResponse> {
        self.complete(ChatRequest::new(messages)).await
    }

    /// Convenience: single user-turn prompt. Returns the assistant's text.
    pub async fn ask(&self, prompt: &str) -> Result<String> {
        let resp = self.chat(vec![ChatMessage::user(prompt)]).await?;
        resp.first_content()
            .map(str::to_string)
            .ok_or_else(|| anyhow!("Chat response contained no choices"))
    }

    /// Convenience: system prompt + single user turn. Returns the assistant's text.
    pub async fn ask_with_system(&self, system: &str, prompt: &str) -> Result<String> {
        let resp = self
            .chat(vec![ChatMessage::system(system), ChatMessage::user(prompt)])
            .await?;
        resp.first_content()
            .map(str::to_string)
            .ok_or_else(|| anyhow!("Chat response contained no choices"))
    }
}

async fn read_stream_chunk<B>(
    bytes: &mut (impl futures::Stream<Item = Result<B, reqwest::Error>> + Unpin),
    timeouts: &super::LemonadeTimeouts,
    first_token_deadline: tokio::time::Instant,
    semantic_seen: bool,
) -> Result<Option<B>> {
    let (deadline, phase) = if semantic_seen {
        (timeouts.stream_idle, "stream idle")
    } else {
        (
            first_token_deadline.saturating_duration_since(tokio::time::Instant::now()),
            "first token",
        )
    };
    anyhow::ensure!(!deadline.is_zero(), "Lemonade {phase} timeout");
    tokio::time::timeout(deadline, bytes.next())
        .await
        .map_err(|_| anyhow!("Lemonade {phase} timeout after {deadline:?}"))?
        .transpose()
        .context("Stream read error")
}

fn direct_event(token: StreamToken) -> Option<ChatEvent> {
    Some(match token {
        StreamToken::FinishReason(_) => return None,
        StreamToken::Usage(usage) => ChatEvent::Usage(usage),
        StreamToken::Thinking(text) => ChatEvent::ReasoningDelta(text),
        StreamToken::Content(text) => ChatEvent::TextDelta(text),
    })
}

enum StreamPublisher {
    Direct(WeakChatEventSink),
    Queue(mpsc::WeakSender<Result<StreamToken>>, CancellationToken),
    Agent(mpsc::Sender<Vec<u8>>),
}

impl StreamPublisher {
    async fn publish(&self, token: StreamToken) -> Result<(), ()> {
        match self {
            Self::Direct(sink) => {
                if let Some(event) = direct_event(token) {
                    sink.send(event).await.map_err(|_| ())?;
                }
            }
            Self::Agent(_) => {} // Rig receives the original event, including tool deltas.
            Self::Queue(tx, cancellation) => {
                let tx = tx.upgrade().ok_or(())?;
                let permit = tx.reserve().await.map_err(|_| ())?;
                let _publish = cancellation.dispatch_permit().map_err(|_| ())?;
                permit.send(Ok(token));
            }
        }
        Ok(())
    }
}

async fn stream_response(
    client: &LemonadeHttpClient,
    body: &impl Serialize,
    publisher: StreamPublisher,
    wire: OnWire,
) -> Result<()> {
    let timeouts = client.connection().timeouts();
    let first_token_deadline = tokio::time::Instant::now() + timeouts.first_token;
    let response = tokio::time::timeout(
        timeouts.first_token,
        client.post_stream("/chat/completions", body),
    )
    .await
    .context("Timed out waiting for chat response headers")?
    .context("Stream init failed")?;
    // Rig's HTTP adapter exposes a bounded event stream, not the socket.
    // Preserve the provider's status and SSE media-type checks here.
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|header| header.to_str().ok())
        .and_then(|value| value.parse::<mime_guess::Mime>().ok());
    anyhow::ensure!(
        response.status() == reqwest::StatusCode::OK
            && content_type.is_some_and(|mime| mime.essence_str() == "text/event-stream"),
        "Unexpected Lemonade chat response status or content type"
    );
    let mut decoder = SseDecoder::default();
    let mut bytes = response.bytes_stream();
    let mut semantic_seen = false;
    let mut finished = false;
    let mut done = false;
    let mut allow_duplicate = false;
    let mut publish = true;
    // The service contract is a final choice, [DONE] and complete HTTP body.
    // Delivery stops independently; never drop a live body on a blocked send.
    while let Some(chunk) =
        read_stream_chunk(&mut bytes, &timeouts, first_token_deadline, semantic_seen).await?
    {
        for event in decoder.push(&chunk) {
            const CANONICAL_DONE: &[u8] = b"data: [DONE]\n\n";
            if done {
                // The pinned proxy can append a second canonical marker if
                // its upstream callback split the first one. Nothing else
                // (including tokenless tool deltas) may follow a terminal.
                anyhow::ensure!(
                    allow_duplicate && event == CANONICAL_DONE,
                    "Chat data after stream terminator"
                );
                allow_duplicate = false;
                continue;
            }
            match decode_sse_event(&event)? {
                SseEvent::Done => {
                    anyhow::ensure!(finished, "Unexpected chat stream terminator");
                    done = true;
                    allow_duplicate = event == CANONICAL_DONE;
                }
                SseEvent::Tokens {
                    tokens,
                    tool_output,
                } => {
                    if tool_output && matches!(publisher, StreamPublisher::Agent(_)) {
                        anyhow::ensure!(!finished, "Tool data after final choice");
                        semantic_seen = true;
                    }
                    semantic_seen |= !tokens.is_empty();
                    for token in tokens {
                        match &token {
                            StreamToken::FinishReason(reason) => {
                                anyhow::ensure!(
                                    !finished && !reason.is_empty(),
                                    "Invalid final chat choice"
                                );
                                finished = true;
                            }
                            StreamToken::Usage(_) => {}
                            _ => anyhow::ensure!(!finished, "Chat data after final choice"),
                        }
                        if publish && !matches!(publisher, StreamPublisher::Agent(_)) {
                            publish = tokio::select! {
                                biased;
                                _ = wire.discard_output.cancelled() => false,
                                result = publisher.publish(token) => result.is_ok(),
                            };
                        }
                    }
                }
            }
            if publish && let StreamPublisher::Agent(tx) = &publisher {
                // Rig correlates and executes tools. Don't turn its logical
                // finish into physical completion: its body stays open until
                // the transport has consumed and validated the entire response.
                publish = tokio::select! {
                    biased;
                    _ = wire.discard_output.cancelled() => false,
                    result = tx.send(event) => result.is_ok(),
                };
            }
        }
    }
    anyhow::ensure!(
        done && !decoder.has_unfinished_event(),
        "Lemonade SSE stream ended without a complete terminal"
    );
    Ok(())
}

#[derive(Default)]
struct SseDecoder {
    buffer: Vec<u8>,
}

impl SseDecoder {
    fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.buffer.extend_from_slice(bytes);
        let mut events = Vec::new();
        while let Some((start, length)) = event_boundary(&self.buffer) {
            // Preserve original framing for Rig and the proxy's exact
            // duplicate-marker exception.
            events.push(self.buffer.drain(..start + length).collect());
        }
        events
    }

    fn has_unfinished_event(&self) -> bool {
        self.buffer.iter().any(|byte| !byte.is_ascii_whitespace())
    }
}

fn event_boundary(bytes: &[u8]) -> Option<(usize, usize)> {
    let lf = bytes
        .windows(2)
        .position(|window| window == b"\n\n")
        .map(|i| (i, 2));
    let crlf = bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|i| (i, 4));
    match (lf, crlf) {
        (Some(left), Some(right)) => Some(if left.0 <= right.0 { left } else { right }),
        (Some(boundary), None) | (None, Some(boundary)) => Some(boundary),
        (None, None) => None,
    }
}

enum SseEvent {
    Done,
    Tokens {
        tokens: Vec<StreamToken>,
        tool_output: bool,
    },
}

fn decode_sse_event(event: &[u8]) -> Result<SseEvent> {
    let event = std::str::from_utf8(event).context("Lemonade SSE event was not valid UTF-8")?;
    let mut data = Vec::new();
    let mut event_name = None;
    for line in event.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with(':') || line.starts_with("id:") {
            continue;
        }
        if let Some(value) = line.strip_prefix("event:") {
            event_name = Some(value.trim());
            continue;
        }
        if let Some(value) = line.strip_prefix("data:") {
            data.push(value.strip_prefix(' ').unwrap_or(value));
        } else if !line.is_empty() {
            return Err(anyhow!("Malformed Lemonade SSE field: {line}"));
        }
    }
    if data.is_empty() {
        return Ok(SseEvent::Tokens {
            tokens: Vec::new(),
            tool_output: false,
        });
    }
    let data = data.join("\n");
    if event_name == Some("error") {
        return Err(anyhow!("Lemonade SSE error event: {data}"));
    }
    if data == "[DONE]" {
        return Ok(SseEvent::Done);
    }
    let chunk: StreamChunk = serde_json::from_str(&data)
        .with_context(|| format!("Malformed Lemonade SSE JSON: {data}"))?;
    if let Some(error) = chunk.error {
        return Err(anyhow!("Lemonade streaming error: {error}"));
    }
    let mut tokens = Vec::new();
    let mut tool_output = false;
    for choice in chunk.choices {
        tool_output |= choice
            .delta
            .tool_calls
            .as_ref()
            .is_some_and(|calls| calls.iter().any(ToolCallDelta::has_output));
        if let Some(thinking) = choice
            .delta
            .reasoning_content
            .filter(|value| !value.is_empty())
        {
            tokens.push(StreamToken::Thinking(thinking));
        }
        if let Some(content) = choice.delta.content.filter(|value| !value.is_empty()) {
            tokens.push(StreamToken::Content(content));
        }
        if let Some(reason) = choice.finish_reason {
            tokens.push(StreamToken::FinishReason(reason));
        }
    }
    if let Some(usage) = chunk.usage {
        tokens.push(StreamToken::Usage(usage));
    }
    Ok(SseEvent::Tokens {
        tokens,
        tool_output,
    })
}

#[cfg(test)]
mod ordinary_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lemonade::LemonadeTimeouts;
    use crate::test_helpers::{GPU_CPU_TEST_LLM_MODEL, require_integration_url};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    pub(super) async fn mock_stream_provider(
        writes: Vec<(std::time::Duration, &[u8])>,
        timeouts: LemonadeTimeouts,
        gpu: Option<Arc<GpuResourceManager>>,
    ) -> (LemonadeChatProvider, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let writes: Vec<_> = writes
            .into_iter()
            .map(|(delay, bytes)| (delay, bytes.to_vec()))
            .collect();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = socket.read(&mut buffer).await.unwrap();
                if read == 0 {
                    return;
                }
                request.extend_from_slice(&buffer[..read]);
            }
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            for (delay, bytes) in writes {
                tokio::time::sleep(delay).await;
                if socket.write_all(&bytes).await.is_err() {
                    break;
                }
            }
        });
        let connection = Arc::new(
            LemonadeConnection::with_credentials(
                &format!("http://{address}/v1"),
                super::super::LemonadeOwnership::External,
                None,
                None,
                timeouts,
            )
            .unwrap(),
        );
        // Some fixtures deliberately time out or truncate responses. Keep
        // those unrecoverable fences local to this mock server.
        let mut provider =
            LemonadeChatProvider::from_connection(connection.clone(), "test-model", gpu);
        provider.serving = ServingAdmission::fixture(&connection, Default::default());
        (provider, server)
    }

    fn downloaded_test_llm(
        catalog: &crate::lemonade::LemonadeServerCatalog,
    ) -> Option<&crate::lemonade::CatalogModel> {
        catalog
            .models
            .iter()
            .find(|model| model.downloaded && model.id == GPU_CPU_TEST_LLM_MODEL)
    }

    fn tokens(event: &[u8]) -> Vec<StreamToken> {
        match decode_sse_event(event).unwrap() {
            SseEvent::Tokens { tokens, .. } => tokens,
            SseEvent::Done => panic!("expected tokens"),
        }
    }

    #[test]
    fn direct_chat_serializes_the_complete_sampling_profile() {
        let messages = vec![ChatMessage::user("hello")];
        let stop = vec!["END".to_string()];
        let body = LemonadeChatReq {
            model: "test-model",
            messages: &messages,
            max_completion_tokens: 321,
            temperature: 0.25,
            top_p: Some(0.8),
            top_k: Some(40),
            min_p: Some(0.05),
            frequency_penalty: Some(0.1),
            presence_penalty: Some(0.2),
            repeat_penalty: Some(1.1),
            seed: Some(7),
            stop: Some(&stop),
            enable_thinking: Some(false),
            stream: true,
            stream_options: Some(StreamOptions {
                include_usage: true,
            }),
        };
        let value = serde_json::to_value(body).unwrap();
        assert_eq!(value["stream_options"]["include_usage"], true);
        assert_eq!(value["max_completion_tokens"], 321);
        assert!((value["top_p"].as_f64().unwrap() - 0.8).abs() < 1e-6);
        assert_eq!(value["top_k"], 40);
        assert!((value["min_p"].as_f64().unwrap() - 0.05).abs() < 1e-6);
        assert!((value["frequency_penalty"].as_f64().unwrap() - 0.1).abs() < 1e-6);
        assert!((value["presence_penalty"].as_f64().unwrap() - 0.2).abs() < 1e-6);
        assert!((value["repeat_penalty"].as_f64().unwrap() - 1.1).abs() < 1e-6);
        assert!(value.get("repetition_penalty").is_none());
        assert_eq!(value["seed"], 7);
        assert_eq!(value["stop"], serde_json::json!(["END"]));
        assert_eq!(value["enable_thinking"], false);
    }

    #[test]
    fn direct_chat_omits_unconfigured_optional_sampling_fields() {
        let messages = vec![ChatMessage::user("hello")];
        let body = LemonadeChatReq {
            model: "test-model",
            messages: &messages,
            max_completion_tokens: 10,
            temperature: 0.7,
            top_p: None,
            top_k: None,
            min_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            repeat_penalty: None,
            seed: None,
            stop: None,
            enable_thinking: None,
            stream: false,
            stream_options: None,
        };
        let value = serde_json::to_value(body).unwrap();
        for field in [
            "stream_options",
            "top_p",
            "top_k",
            "min_p",
            "frequency_penalty",
            "presence_penalty",
            "repeat_penalty",
            "seed",
            "stop",
            "enable_thinking",
        ] {
            assert!(value.get(field).is_none(), "unexpected field {field}");
        }
    }

    #[test]
    fn sse_decoder_handles_arbitrary_fragmentation_and_multiple_events() {
        let wire = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"one\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"why\"}}]}\r\n\r\n",
            "data: [DONE]\n\n"
        )
        .as_bytes();
        for split in 0..=wire.len() {
            let mut decoder = SseDecoder::default();
            let mut events = decoder.push(&wire[..split]);
            events.extend(decoder.push(&wire[split..]));
            assert_eq!(events.len(), 3, "split at {split}");
            assert_eq!(tokens(&events[0]), vec![StreamToken::Content("one".into())]);
            assert_eq!(
                tokens(&events[1]),
                vec![StreamToken::Thinking("why".into())]
            );
            assert!(matches!(decode_sse_event(&events[2]), Ok(SseEvent::Done)));
            assert!(!decoder.has_unfinished_event());
        }
    }

    #[test]
    fn sse_surfaces_finish_reason_and_usage() {
        let event = br#"data: {"choices":[{"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":2,"completion_tokens":3,"total_tokens":5}}"#;
        assert_eq!(
            tokens(event),
            vec![
                StreamToken::FinishReason("length".into()),
                StreamToken::Usage(ChatUsage {
                    prompt_tokens: 2,
                    completion_tokens: 3,
                    total_tokens: 5,
                }),
            ]
        );
    }

    #[tokio::test]
    async fn stream_delivers_the_usage_only_chunk_after_finish_reason() {
        let (provider, server) = mock_stream_provider(
            vec![(
                std::time::Duration::ZERO,
                concat!(
                    ": keepalive\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"pong\"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":1,\"total_tokens\":3}}\n\n",
                    "data: [DONE]\n\n",
                )
                .as_bytes(),
            )],
            LemonadeTimeouts::default(),
            None,
        )
        .await;
        let mut stream =
            provider.complete_stream(ChatRequest::new(vec![ChatMessage::user("ping")]));
        assert_eq!(
            stream.recv().await.unwrap().unwrap(),
            StreamToken::Content("pong".into())
        );
        assert_eq!(
            stream.recv().await.unwrap().unwrap(),
            StreamToken::FinishReason("stop".into())
        );
        assert_eq!(
            stream.recv().await.unwrap().unwrap(),
            StreamToken::Usage(ChatUsage {
                prompt_tokens: 2,
                completion_tokens: 1,
                total_tokens: 3,
            })
        );
        assert!(stream.recv().await.is_none());
        server.await.unwrap();
    }

    #[test]
    fn sse_accepts_multiline_data_with_crlf_framing() {
        let event = b"event: message\r\ndata: {\"choices\":[{\"delta\":\r\ndata: {\"content\":\"joined\"}}]}\r\n";
        assert_eq!(tokens(event), vec![StreamToken::Content("joined".into())]);
    }

    #[tokio::test]
    async fn direct_run_delivers_trailing_usage_and_observes_errors_after_finish() {
        let gpu = GpuResourceManager::new();
        for clean in [true, false] {
            let tail = if clean {
                "data: [DONE]\n\n"
            } else {
                "data: {\"error\":{\"message\":\"late error\"}}\n\n"
            };
            let (provider, server) = mock_stream_provider(vec![
                (std::time::Duration::ZERO, concat!(
                    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":1,\"total_tokens\":3}}\n\n"
                ).as_bytes()),
                (std::time::Duration::ZERO, tail.as_bytes())
            ], LemonadeTimeouts::default(), Some(gpu.clone())).await;
            let mut run = provider.start_run(
                ChatRequest::new(vec![ChatMessage::user("ping")]),
                ChatRunContext {
                    gpu: Some(gpu.clone()),
                    profile: None,
                    cancellation: Default::default(),
                },
            );
            assert!(matches!(
                run.events.recv().await,
                Some(ChatEvent::Usage(ChatUsage {
                    total_tokens: 3,
                    ..
                }))
            ));
            assert!(run.events.recv().await.is_none());
            let outcome = run.completion.await;
            if clean {
                assert_eq!(outcome.unwrap(), None);
            } else {
                assert!(
                    matches!(outcome, Err(ChatRunError::Provider(e)) if e.contains("late error"))
                );
            }
            assert_eq!(gpu.current_workload(), super::super::GpuWorkload::Idle);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn rig_switches_to_idle_timeout_only_for_generated_tool_output() {
        use std::time::Duration;
        for (delta, expected) in [
            (r#"{"role":"assistant","content":""}"#, "first token"),
            (
                r#"{"tool_calls":[{"index":0,"id":"call","function":{"name":"","arguments":""}}]}"#,
                "first token",
            ),
            (
                r#"{"tool_calls":[{"index":0,"function":{"name":"upsert_node"}}]}"#,
                "stream idle",
            ),
            (
                r#"{"tool_calls":[{"index":0},{"index":1,"function":{"arguments":"}"}}]}"#,
                "stream idle",
            ),
        ] {
            let first = format!(": keepalive\n\ndata: {{\"choices\":[{{\"delta\":{delta}}}]}}\n\n");
            let timeouts = LemonadeTimeouts {
                first_token: Duration::from_millis(200),
                stream_idle: Duration::from_millis(100),
                ..Default::default()
            };
            let (provider, server) = mock_stream_provider(
                vec![
                    (Duration::ZERO, first.as_bytes()),
                    (Duration::from_secs(2), b"data: [DONE]\n\n"),
                ],
                timeouts,
                None,
            )
            .await;
            let cancellation = CancellationToken::new();
            let session = provider.generation(None, &cancellation).await.unwrap();
            let (tx, rx) = mpsc::channel(2);
            let error = session
                .request(&cancellation, move |wire| async move {
                    stream_response(
                        &provider.client,
                        &serde_json::json!({"stream":true}),
                        StreamPublisher::Agent(tx),
                        wire,
                    )
                    .await
                })
                .await
                .unwrap_err();
            assert_eq!(rx.len(), 2, "both events must reach the Rig adapter");
            assert!(
                error.to_string().contains(&format!("{expected} timeout")),
                "{error}"
            );
            server.abort();
        }
    }

    #[tokio::test]
    async fn stream_enforces_first_semantic_token_and_idle_timeouts() {
        let mut timeouts = LemonadeTimeouts::default();
        timeouts.first_token = std::time::Duration::from_millis(40);
        timeouts.stream_idle = std::time::Duration::from_millis(40);
        let (provider, server) = mock_stream_provider(
            vec![
                (std::time::Duration::from_millis(10), b": keepalive\n\n"),
                (std::time::Duration::from_millis(80), b"data: [DONE]\n\n"),
            ],
            timeouts,
            None,
        )
        .await;
        let mut stream = provider.complete_stream(ChatRequest::new(vec![ChatMessage::user("x")]));
        let error = tokio::time::timeout(std::time::Duration::from_secs(1), stream.recv())
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(error.to_string().contains("first token timeout"));
        server.abort();

        let (provider, server) = mock_stream_provider(
            vec![
                (
                    std::time::Duration::ZERO,
                    b"data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n",
                ),
                (std::time::Duration::from_millis(80), b"data: [DONE]\n\n"),
            ],
            timeouts,
            None,
        )
        .await;
        let mut stream = provider.complete_stream(ChatRequest::new(vec![ChatMessage::user("x")]));
        assert!(matches!(
            stream.recv().await.unwrap().unwrap(),
            StreamToken::Content(_)
        ));
        let error = stream.recv().await.unwrap().unwrap_err();
        assert!(error.to_string().contains("stream idle timeout"));
        server.abort();
    }

    #[tokio::test]
    async fn receiver_cancellation_releases_gpu_guard() {
        let mut writes = Vec::new();
        for _ in 0..20 {
            writes.push((
                std::time::Duration::from_millis(5),
                b"data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n" as &'static [u8],
            ));
        }
        let gpu = GpuResourceManager::new();
        let (provider, server) =
            mock_stream_provider(writes, LemonadeTimeouts::default(), Some(gpu.clone())).await;
        let mut stream = provider.complete_stream(ChatRequest::new(vec![ChatMessage::user("x")]));
        let _ = stream.recv().await;
        assert_eq!(gpu.current_workload(), super::super::GpuWorkload::LlmActive);
        drop(stream);
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while gpu.current_workload() != super::super::GpuWorkload::Idle {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn token_cancellation_interrupts_first_token_wait_and_releases_gpu() {
        let gpu = GpuResourceManager::new();
        let (provider, server) = mock_stream_provider(
            vec![(
                std::time::Duration::from_secs(5),
                b"data: [DONE]\n\n" as &'static [u8],
            )],
            LemonadeTimeouts::default(),
            Some(gpu.clone()),
        )
        .await;
        let cancellation = crate::queue::CancellationToken::new();
        let mut stream = provider.complete_stream_with_cancellation(
            ChatRequest::new(vec![ChatMessage::user("x")]),
            cancellation.clone(),
        );
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while gpu.current_workload() != super::super::GpuWorkload::LlmActive {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        cancellation.cancel();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), stream.recv())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(gpu.current_workload(), super::super::GpuWorkload::Idle);
        server.abort();
    }

    #[tokio::test]
    async fn token_cancellation_interrupts_established_stream() {
        let gpu = GpuResourceManager::new();
        let (provider, server) = mock_stream_provider(
            vec![
                (
                    std::time::Duration::ZERO,
                    b"data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n",
                ),
                (std::time::Duration::from_secs(5), b"data: [DONE]\n\n"),
            ],
            LemonadeTimeouts::default(),
            Some(gpu.clone()),
        )
        .await;
        let cancellation = crate::queue::CancellationToken::new();
        let mut stream = provider.complete_stream_with_cancellation(
            ChatRequest::new(vec![ChatMessage::user("x")]),
            cancellation.clone(),
        );
        assert!(matches!(
            stream.recv().await.unwrap().unwrap(),
            StreamToken::Content(_)
        ));
        cancellation.cancel();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), stream.recv())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(gpu.current_workload(), super::super::GpuWorkload::Idle);
        server.abort();
    }

    #[test]
    fn sse_rejects_malformed_json_protocol_and_server_errors() {
        assert!(decode_sse_event(b"data: {not-json}").is_err());
        assert!(decode_sse_event(b"unexpected: value").is_err());
        assert!(decode_sse_event(b"data: \xff").is_err());
        assert!(decode_sse_event(b"event: error\ndata: failed").is_err());
        let error = decode_sse_event(br#"data: {"error":{"message":"boom"}}"#)
            .err()
            .expect("server error must be surfaced");
        assert!(error.to_string().contains("boom"));
    }

    #[tokio::test]
    async fn test_chat_request_returns_valid_response() {
        let url = require_integration_url!();
        let catalog = crate::lemonade::LemonadeServerCatalog::discover(&url)
            .await
            .unwrap();
        let Some(llm) = downloaded_test_llm(&catalog) else {
            eprintln!("SKIP: {GPU_CPU_TEST_LLM_MODEL} is not downloaded");
            return;
        };
        let gpu = GpuResourceManager::new();
        let chat = LemonadeChatProvider::new(&url, &llm.id, Some(gpu));

        let request = ChatRequest::new(vec![ChatMessage::user("Reply with: pong")])
            .with_max_tokens(4)
            .with_temperature(0.0);
        let response = chat.complete(request).await.expect("Chat request failed");
        assert!(!response.id.is_empty(), "Chat response should have an id");
        assert!(
            !response.choices.is_empty(),
            "Chat response should contain at least one choice"
        );
    }

    #[tokio::test]
    async fn test_chat_request_with_overrides() {
        let url = require_integration_url!();
        let catalog = crate::lemonade::LemonadeServerCatalog::discover(&url)
            .await
            .unwrap();
        let Some(llm) = downloaded_test_llm(&catalog) else {
            eprintln!("SKIP: {GPU_CPU_TEST_LLM_MODEL} is not downloaded");
            return;
        };
        let gpu = GpuResourceManager::new();
        let chat = LemonadeChatProvider::new(&url, &llm.id, Some(gpu));

        let req = ChatRequest::new(vec![ChatMessage::user("Count to three.")])
            .with_max_tokens(64)
            .with_temperature(0.1);

        let resp = chat.complete(req).await.unwrap();
        assert!(resp.first_content().is_some());
    }
}
