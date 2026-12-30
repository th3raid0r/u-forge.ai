mod citations;
#[cfg(feature = "ui-driver")]
mod driver;
mod history;
mod macros;
mod recovery;
mod render;
mod run;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use gpui::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui::{
    App, ClipboardItem, Context, Entity, EntityId, EventEmitter, FocusHandle, Focusable,
    ListAlignment, ListState, MouseButton, MouseDownEvent, Pixels, Point, Window, div, list,
    prelude::*, px, relative, rgb, rgba,
};
use u_forge_agent::{
    AgentParams, AgentRunRequest, GraphAgent, HistoryMessage, ScriptMacro, select_history_window,
};
use u_forge_core::{
    AppConfig, AssistantMode, ChatConfig, ChatDeviceConfig, ChatMessage, ChatRequest,
    EffectiveAgentBudget, KnowledgeGraph, LemonadeRuntime, LemonadeRuntimeProfile,
    ModelLoadOptions, MutationRun, ReasoningPolicy,
    config::{ReasoningControl, SamplingOverrides},
    lemonade::catalog::LogicalModelId,
    lemonade::{
        ChatRunCompletion, ChatRunContext, ChatRunHandle, EffectiveChatLimits,
        LemonadeChatProvider, SelectedModel, chat_selection::ChatProfile,
    },
    queue::CancellationToken,
};

use crate::chat_history::{ChatHistoryStore, ChatSessionSummary, StoredChatMessage};
use crate::chat_message::{ChatMessageRole, ChatMessageView};
use crate::editable::{TextFieldView, TextSubmit};
use crate::selection_model::SelectionModel;

use crate::ui::theme::UiTheme;

use run::{ChatRunEvent, ChatRunReducer, ChatRunTerminal};

// ── Events ────────────────────────────────────────────────────────────────────

pub(crate) struct ConnectRequested;

pub(crate) struct ChatDemand;
impl EventEmitter<ChatDemand> for ChatPanel {}
impl EventEmitter<ConnectRequested> for ChatPanel {}
pub(crate) struct ToggleAssistantZoomRequested;
impl EventEmitter<ToggleAssistantZoomRequested> for ChatPanel {}

// ── ChatPanel ───────────────────────────────────────────────────────────────

use crate::ui::popup::Popup;
use gpui::component::menu::PopupMenuItem;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum ProfileReloadState {
    #[default]
    Ready,
    Reloading,
    Failed(String),
}

impl ProfileReloadState {
    fn is_reloading(&self) -> bool {
        matches!(self, Self::Reloading)
    }

    fn error(&self) -> Option<&str> {
        match self {
            Self::Failed(error) => Some(error),
            Self::Ready | Self::Reloading => None,
        }
    }
}

fn assistant_controls_locked(
    streaming: bool,
    _connecting: bool,
    _reload_state: &ProfileReloadState,
) -> bool {
    streaming
}

struct ProfileReload {
    cancellation: CancellationToken,
    observer: gpui::Task<()>,
}

struct QueuedSend {
    thinking_requested: bool,
    assistant_mode: AssistantMode,
    request_config: Option<Arc<AppConfig>>,
    binding: Option<MutationRun>,
    expected: Option<ChatProfile>,
    remote: Option<u_forge_core::lemonade::catalog::RemoteRoute>,
    text: String,
    history: Vec<HistoryMessage>,
    cancellation: CancellationToken,
}

enum ComposerNotice {
    Profile(String),
    Error(String),
    ReopenChat(String),
}

pub(crate) struct ChatPanel {
    macros: Arc<[ScriptMacro]>,
    macro_page: Option<macros::Page>,
    macro_error: Option<String>,
    focus: FocusHandle,
    zoomed: bool,
    /// The text input field for composing messages.
    input_field: Entity<TextFieldView>,
    /// When true, pressing Enter submits; Shift+Enter inserts a newline.
    /// When false, Enter inserts a newline; Ctrl/Cmd+Enter and Send submit in either mode.
    enter_to_submit: bool,
    /// Chat message entities. Each message owns its own rendering state so
    /// streaming token deltas only invalidate the target entity, not the panel.
    messages: Vec<Entity<ChatMessageView>>,
    /// Whether a response is currently streaming.
    streaming: bool,
    /// UI observer. Retired observers drain to completion without presenting.
    stream_completion: Option<ChatRunCompletion>,
    stream_report: Option<recovery::ReportFuture>,
    // Superseded observers normally join themselves. Keep their completion
    // available if shutdown races their last poll.
    retired_runs: Vec<ChatRunCompletion>,
    stream_task: Option<gpui::Task<()>>,
    /// Explicit owner for runtime loading, provider streams, and agent tools.
    stream_cancellation: Option<CancellationToken>,
    // Managed rediscovery may replace the picker while this run is still active.
    stream_is_remote: bool,
    #[cfg(test)]
    pub(crate) observer_gate: Option<tokio::sync::oneshot::Receiver<()>>,
    /// Normalizes both transports and admits exactly one terminal transition.
    run_reducer: ChatRunReducer,
    /// During streaming: handle to the Thinking message entity being appended to
    /// (lazily created on the first ReasoningDelta / Thinking token).
    streaming_thinking: Option<Entity<ChatMessageView>>,
    /// During streaming: handle to the current Assistant message entity being
    /// appended to (lazily created on the first TextDelta / Content token; reset
    /// after each tool call so the next text creates a new message).
    streaming_assistant: Option<Entity<ChatMessageView>>,
    /// Assistant row shown immediately while model/capability readiness is
    /// being awaited. The first semantic event reuses or removes this row.
    pending_assistant: Option<Entity<ChatMessageView>>,
    /// Drives the lightweight dot animation in the pending Assistant row.
    pending_animation_task: Option<gpui::Task<()>>,
    /// During streaming: tool-call entities indexed by their internal_id, so
    /// `ToolResult` events can target the right entry directly.
    streaming_tool_calls: HashMap<String, Entity<ChatMessageView>>,
    /// Available LLM models (populated after Lemonade init).
    available_models: Vec<AvailableModel>,
    /// Index into `available_models` for the currently selected model.
    selected_model_idx: usize,

    model_focus: FocusHandle,
    pub(crate) model_owner: Option<gpui::WeakEntity<crate::AppView>>,
    options_focus: FocusHandle,
    toolbar_menu: Option<Popup>,
    /// The active chat provider for direct streaming (None until Lemonade is discovered).
    chat_provider: Option<LemonadeChatProvider>,
    cpu_only: bool,
    cpu_chat: Option<Arc<u_forge_core::lemonade::cpu_chat::CpuChat>>,
    /// Serializes model/reasoning profile reloads before inference.
    runtime: Option<Arc<LemonadeRuntime>>,
    /// Lemonade applies this mode only after a full profile reload.
    reasoning_enabled: bool,
    reasoning_control: ReasoningControl,
    /// User-visible lifecycle for explicit model/reasoning profile activation.
    profile_reload_state: ProfileReloadState,
    /// The GPUI observer alone cannot cancel a background runtime wait.
    profile_reload_task: Option<ProfileReload>,
    /// True while a do_init_lemonade call is in flight (after ConnectRequested emitted).
    connecting: bool,
    profile_pending: bool,
    pub(crate) managed_demand: bool,
    /// Exact registration, independent of whether its weights are ready.
    pub(crate) demand_target: Option<ChatProfile>,
    composer_notice: Option<ComposerNotice>,
    /// Assistant agent with graph tools (None until Lemonade + graph are wired up).
    /// When present, messages are routed through the agent loop instead of direct streaming.
    agent: Option<Arc<GraphAgent>>,
    pub(crate) library_standard: Option<Arc<u_forge_core::queue::InferenceQueue>>,
    pub(crate) macro_hq: Option<Arc<u_forge_core::queue::InferenceQueue>>,
    pub(crate) assistant_mode: AssistantMode,
    request_config: Option<Arc<AppConfig>>,
    workspace: Option<(Arc<KnowledgeGraph>, Entity<SelectionModel>)>,
    /// Metadata makes the chrome usable immediately, but sends wait here until
    /// retrieval and reranking finish activating so tool-capable models do not
    /// accidentally fall back to direct chat during startup.
    capabilities_loading: bool,
    queued_send: Option<QueuedSend>,
    /// System prompt from config.
    system_prompt: String,
    /// Tokio runtime for async chat calls.
    tokio_rt: Arc<tokio::runtime::Runtime>,
    /// Subscription for the Enter-submit event from the input field.
    _submit_sub: gpui::Subscription,
    /// Virtualized list state for the message area (only renders visible items).
    transcript: Entity<MessageScrollerState>,
    // Virtualized rows cannot hear mouse-down-out when a new selection starts.
    selection_row: Option<gpui::WeakEntity<ChatMessageView>>,
    /// Virtualized list state for the session history dropdown. Prevents
    /// O(N) row allocation per frame when the dropdown is open and the user
    /// has accumulated many sessions.
    history_list_state: ListState,
    /// Chat history persistence store (None if DB couldn't be opened).
    history_store: Option<ChatHistoryStore>,
    /// ID of the currently active chat session.
    current_session_id: Option<String>,
    citation_cache: citations::CitationCache,
    /// Cached list of session summaries for the dropdown.
    session_list: Vec<ChatSessionSummary>,
    /// Whether the history selector dropdown is open.
    history_dropdown_open: bool,
    /// CPU time (µs) spent building the element tree in the last render call.
    pub(crate) last_render_us: u64,
    context_menu: Option<Popup>,
}

pub(crate) fn device_generation<'a>(
    chat: &'a ChatConfig,
    slot: Option<&str>,
) -> &'a ChatDeviceConfig {
    match slot {
        Some("gpu") => &chat.gpu,
        Some("npu") => &chat.npu,
        _ => &chat.cpu,
    }
}

struct DirectTurn {
    request: ChatRequest,
    text: String,
    history: Vec<HistoryMessage>,
    system: String,
    context: usize,
}

impl DirectTurn {
    fn start(mut self, provider: &LemonadeChatProvider, context: ChatRunContext) -> ChatRunHandle {
        let ceiling = self
            .request
            .max_tokens
            .unwrap_or(provider.default_max_tokens);
        provider.start_run_with(context, move |loaded| {
            let Some(loaded) = loaded else {
                return Ok(self.unprofiled());
            };
            let (history, generation) = u_forge_agent::fit_direct_history(
                &self.history,
                &self.system,
                &self.text,
                self.context.min(loaded),
                ceiling,
            )?;
            self.request.max_tokens = Some(generation);
            Ok(self.finish(history))
        })
    }

    fn unprofiled(self) -> ChatRequest {
        let history = select_history_window(&self.history, &self.system, &self.text, self.context);
        self.finish(history)
    }

    fn finish(mut self, history: Vec<HistoryMessage>) -> ChatRequest {
        if !self.system.is_empty() {
            self.request.messages.push(ChatMessage::system(self.system));
        }
        for msg in history {
            self.request.messages.push(match msg.role.as_str() {
                "user" => ChatMessage::user(msg.content),
                "system" => ChatMessage::system(msg.content),
                _ => ChatMessage::assistant(msg.content),
            });
        }
        self.request.messages.push(ChatMessage::user(self.text));
        self.request
    }
}

/// Activation captures identity and generation limits, not sampling.
#[derive(Debug, Clone)]
pub(crate) struct AvailableModel {
    pub(crate) base_name: Option<String>,
    pub(crate) model_id: String,
    pub(crate) checkpoint: String,
    pub(crate) recipe: String,
    pub(crate) backend: Option<String>,
    pub(crate) load_options: ModelLoadOptions,
    pub(crate) tool_capable: bool,
    pub(crate) reasoning_capable: bool,
    pub(crate) logical: Option<LogicalModelId>,
    pub(crate) generation: ChatDeviceConfig,
    pub(crate) effective_limits: Option<EffectiveChatLimits>,
    pub(crate) max_tool_turns: usize,
    pub(crate) agent_budget: EffectiveAgentBudget,
}

impl From<&SelectedModel> for AvailableModel {
    fn from(sel: &SelectedModel) -> Self {
        let mut load_options = sel.load_opts.clone();
        if sel.recipe == "llamacpp" {
            load_options.llamacpp_backend = sel.backend.clone();
        }
        Self {
            base_name: None,
            model_id: sel.model_id.clone(),
            checkpoint: sel.checkpoint.clone(),
            recipe: sel.recipe.clone(),
            backend: sel.backend.clone(),
            load_options,
            tool_capable: sel.tool_capable,
            reasoning_capable: sel.reasoning_capable,
            logical: None,
            generation: ChatDeviceConfig::default(),
            effective_limits: None,
            max_tool_turns: u_forge_core::ChatConfig::default_max_tool_turns(),
            agent_budget: EffectiveAgentBudget::default(),
        }
    }
}

impl AvailableModel {
    pub(crate) fn with_chat_profile(
        mut self,
        generation: ChatDeviceConfig,
        effective_limits: Option<EffectiveChatLimits>,
        max_tool_turns: usize,
        agent_budget: EffectiveAgentBudget,
    ) -> Self {
        self.generation = generation;
        self.effective_limits = effective_limits;
        self.max_tool_turns = max_tool_turns;
        self.agent_budget = agent_budget;
        self
    }

    /// Fit the saved request ceiling to the resolved context, not the loaded
    /// model identity. Remote registrations keep their existing settings.
    fn apply_request_settings(&mut self, chat: &ChatConfig) {
        if self.recipe == "cloud" {
            return;
        }
        let slot = device_generation(chat, self.device_slot());
        self.generation.clone_from(slot);
        if let Some(limits) = &mut self.effective_limits {
            let generation = slot
                .max_tokens
                .map_or(chat.response_reserve, |n| n as usize)
                .min(limits.context);
            limits.direct_generation = generation;
            limits.agent_generation = generation;
        }
    }

    pub(crate) fn agent_params(
        &self,
        assistant_mode: AssistantMode,
        sampling: SamplingOverrides,
    ) -> AgentParams {
        AgentParams {
            system_prompt: None,
            assistant_mode,
            temperature: sampling.temperature.map(f64::from),
            max_tokens: self
                .effective_limits
                .as_ref()
                .map(|limits| limits.agent_generation as u64)
                .or_else(|| self.generation.max_tokens.map(u64::from)),
            top_p: sampling.top_p.map(f64::from),
            top_k: sampling.top_k,
            min_p: sampling.min_p.map(f64::from),
            frequency_penalty: sampling.frequency_penalty.map(f64::from),
            presence_penalty: sampling.presence_penalty.map(f64::from),
            repetition_penalty: sampling.repetition_penalty.map(f64::from),
            seed: sampling.seed,
            stop: self.generation.stop.clone(),
            max_tool_turns: self.max_tool_turns,
            budget: self.agent_budget.clone(),
        }
    }

    fn device_slot(&self) -> Option<&'static str> {
        u_forge_core::lemonade::selector::chat_device_slot(&self.recipe, self.backend.as_deref())
    }

    /// Keep registry identifiers recognizable while removing packaging noise
    /// that is not useful to a non-technical model picker.
    fn display_name(&self) -> String {
        if let Some(name) = &self.base_name {
            return name.clone();
        }
        let basename = self.model_id.rsplit('/').next().unwrap_or(&self.model_id);
        let without_extension = basename
            .strip_suffix(".gguf")
            .or_else(|| basename.strip_suffix(".GGUF"))
            .unwrap_or(basename);
        let without_packaging = without_extension
            .strip_suffix("-GGUF")
            .unwrap_or(without_extension);
        without_packaging.replace(['-', '_'], " ")
    }

    fn device_label(&self) -> &'static str {
        if self.recipe == "cloud" {
            return "Remote";
        }
        match self.device_slot() {
            Some("gpu") => "GPU",
            Some("npu") => "NPU",
            Some("cpu") => "CPU",
            _ => "",
        }
    }

    fn picker_label(&self) -> String {
        let name = self.display_name();
        let device = self.device_label();
        if device.is_empty() {
            name
        } else {
            format!("{name} ({device})")
        }
    }
}

/// Provider metadata is rebuilt during settings changes and reconnects. Keep
/// the feature-scoped runtime when the underlying connection is unchanged so
/// it retains ownership of the currently active chat model and can release it
/// before the replacement model is loaded.
fn runtime_for_provider_refresh(
    current: Option<&Arc<LemonadeRuntime>>,
    replacement: Arc<LemonadeRuntime>,
) -> Arc<LemonadeRuntime> {
    current
        .filter(|runtime| Arc::ptr_eq(runtime.connection(), replacement.connection()))
        .cloned()
        .unwrap_or(replacement)
}

impl ChatPanel {
    #[cfg(test)]
    fn new(
        system_prompt: String,
        db_path: &Path,
        tokio_rt: Arc<tokio::runtime::Runtime>,
        zoomed: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::for_workspace(system_prompt, db_path, tokio_rt, zoomed, None, cx)
    }

    pub(crate) fn for_workspace(
        system_prompt: String,
        db_path: &Path,
        tokio_rt: Arc<tokio::runtime::Runtime>,
        zoomed: bool,
        workspace: Option<(Arc<KnowledgeGraph>, Entity<SelectionModel>)>,
        cx: &mut Context<Self>,
    ) -> Self {
        let input_field = cx.new(|cx| {
            let mut field = TextFieldView::new(true, "Type a message...", cx);
            field.submit_on_enter = true;
            field
        });

        cx.on_release(|panel: &mut Self, app| panel.shutdown_run(app))
            .detach();

        let submit_sub = cx.subscribe(&input_field, |this: &mut Self, _, _ev: &TextSubmit, cx| {
            this.do_send(cx);
        });

        // Open chat history store (non-fatal if it fails).
        let history_store = match ChatHistoryStore::open(db_path) {
            Ok(store) => Some(store),
            Err(e) => {
                eprintln!("Warning: chat history unavailable: {e}");
                None
            }
        };

        // Load the session list and resume the most recent session if one exists.
        let session_list = history_store
            .as_ref()
            .and_then(|s| s.list_sessions().ok())
            .unwrap_or_default();

        let mut current_session_id = None;
        let mut messages = Vec::new();
        if let (Some(store), Some(first)) = (&history_store, session_list.first()) {
            let graph = workspace.as_ref().map(|(graph, _)| graph.as_ref());
            match Self::restore_messages(store, first, graph, cx) {
                Ok(rows) => {
                    current_session_id = Some(first.id.clone());
                    messages = rows;
                }
                Err(error) => tracing::warn!(%error, "Cannot resume Assistant history"),
            }
        }
        let msg_count = messages.len();

        let mut panel = Self {
            focus: cx.focus_handle(),
            zoomed,
            input_field,
            enter_to_submit: true,
            messages,
            streaming: false,
            stream_task: None,
            stream_completion: None,
            stream_report: None,
            retired_runs: Vec::new(),
            stream_cancellation: None,
            stream_is_remote: false,
            #[cfg(test)]
            observer_gate: None,
            run_reducer: ChatRunReducer::default(),
            streaming_thinking: None,
            streaming_assistant: None,
            pending_assistant: None,
            pending_animation_task: None,
            streaming_tool_calls: HashMap::new(),
            available_models: Vec::new(),
            selected_model_idx: 0,

            model_focus: cx.focus_handle().tab_stop(true),
            model_owner: None,
            options_focus: cx.focus_handle().tab_stop(true),
            toolbar_menu: None,
            chat_provider: None,
            cpu_only: false,
            cpu_chat: None,
            runtime: None,
            reasoning_enabled: true,
            reasoning_control: ReasoningControl::Request,
            profile_reload_state: ProfileReloadState::Ready,
            profile_reload_task: None,
            connecting: false,
            profile_pending: false,
            managed_demand: false,
            demand_target: None,
            composer_notice: None,
            agent: None,
            library_standard: None,
            macro_hq: None,
            assistant_mode: AssistantMode::default(),
            request_config: None,
            macros: Arc::default(),
            macro_page: None,
            macro_error: None,
            workspace,
            capabilities_loading: false,
            queued_send: None,
            system_prompt,
            tokio_rt,
            _submit_sub: submit_sub,
            transcript: cx.new(|cx| {
                // Give unseen history a share of the scrollbar without laying
                // out every message. Real heights replace this estimate on reveal.
                MessageScrollerState::new(msg_count, cx)
                    .with_alignment(ListAlignment::Bottom)
                    .with_uniform_item_height(px(80.))
            }),
            selection_row: None,
            history_list_state: ListState::new(session_list.len(), ListAlignment::Top, px(200.0)),
            history_store,
            current_session_id,
            citation_cache: Default::default(),
            session_list,
            history_dropdown_open: false,
            last_render_us: 0,
            context_menu: None,
        };
        if let (Some(store), Some((graph, _))) = (&panel.history_store, &panel.workspace) {
            match graph.world_id().and_then(|id| store.macros(id)) {
                Ok(scripts) => panel.macros = scripts.into(),
                Err(error) => panel.macro_error = Some(format!("Cannot load macros: {error}")),
            }
        }
        panel
    }

    pub(crate) fn set_zoomed(&mut self, zoomed: bool) {
        self.zoomed = zoomed;
    }

    pub(crate) fn use_cpu_chat_only(&mut self) {
        self.cpu_only = true;
    }

    pub(crate) fn set_cpu_chat(
        &mut self,
        chat: Arc<u_forge_core::lemonade::cpu_chat::CpuChat>,
        config: &u_forge_core::AppConfig,
    ) {
        use u_forge_core::lemonade::cpu_chat::{CONTEXT, MODEL};
        assert!(
            self.cpu_only
                && self.runtime.is_none()
                && self.agent.is_none()
                && self.chat_provider.is_none()
        );
        self.cpu_chat = Some(chat);
        let generation = config.chat.cpu.clone();
        let tokens = generation
            .max_tokens
            .map_or(config.chat.response_reserve, |n| n as usize);
        self.available_models = vec![AvailableModel {
            base_name: None,
            model_id: MODEL.into(),
            checkpoint: String::new(),
            recipe: "llamacpp".into(),
            backend: Some("cpu".into()),
            load_options: ModelLoadOptions::default(),
            tool_capable: false,
            reasoning_capable: false,
            logical: Some(u_forge_core::lemonade::cpu_chat::logical_model()),
            generation,
            effective_limits: Some(EffectiveChatLimits {
                load_context: Some(CONTEXT),
                context: CONTEXT,
                direct_generation: tokens.min(CONTEXT),
                agent_generation: 0,
                diagnostics: vec![],
            }),
            max_tool_turns: 0,
            agent_budget: EffectiveAgentBudget {
                context_tokens: CONTEXT,
                repeated_call_limit: 0,
            },
        }];
        self.selected_model_idx = 0;
        self.connecting = false;
        self.apply_selected_chat_profile();
    }

    pub(crate) fn set_request_config(&mut self, config: Arc<AppConfig>) {
        self.set_assistant_mode(config.chat.assistant_mode);
        self.request_config = Some(config);
    }

    pub(crate) fn has_provider(&self) -> bool {
        if self.cpu_only {
            self.cpu_chat.is_some()
        } else {
            self.chat_provider.is_some() || self.agent.is_some()
        }
    }

    /// Called from AppView after Lemonade init discovers LLM models.
    pub(crate) fn set_provider(
        &mut self,
        provider: LemonadeChatProvider,
        models: Vec<AvailableModel>,
        preferred_idx: usize,
        runtime: Arc<LemonadeRuntime>,
        reasoning_control: ReasoningControl,
    ) {
        if self.cpu_only {
            return;
        }
        self.available_models = models;
        self.selected_model_idx = preferred_idx;
        self.runtime = Some(runtime_for_provider_refresh(self.runtime.as_ref(), runtime));
        self.reasoning_control = reasoning_control;
        self.chat_provider = Some(provider);
        self.apply_selected_chat_profile();
        self.connecting = false;
        self.profile_reload_state = ProfileReloadState::Ready;
        self.supersede_profile_reload();
    }

    fn set_assistant_mode(&mut self, mode: AssistantMode) {
        if self.assistant_mode == mode {
            return;
        }
        self.assistant_mode = mode;
        // Recompute a direct-chat notice without hiding connection or retry errors.
        if matches!(
            self.composer_notice,
            None | Some(ComposerNotice::Profile(_))
        ) {
            self.apply_selected_chat_profile();
        }
    }

    fn apply_selected_chat_profile(&mut self) {
        let Some(model) = self.available_models.get(self.selected_model_idx) else {
            return;
        };
        let mut notes = Vec::new();
        if self.assistant_mode == AssistantMode::Chat {
            notes.push(if self.cpu_only {
                "Chat mode needs a Lemonade Assistant route, not the direct-only CPU pilot.".into()
            } else {
                "Chat · Best Match before answering · no tools or edits.".into()
            });
        } else if !model.tool_capable {
            notes.push(if self.assistant_mode == AssistantMode::Code {
                "Code mode requires a model with tool calling.".into()
            } else if self.cpu_only {
                "Verified CPU profile · direct chat only (no tools or thinking).".into()
            } else {
                "Selected model does not advertise tool calling; using direct chat.".into()
            });
        }
        if self.assistant_mode != AssistantMode::Chat
            && model.tool_capable
            && model.recipe != "cloud"
            && let Some(tokens) = model.load_options.ctx_size
            && tokens < u_forge_core::lemonade::ASSISTANT_MIN_CONTEXT
        {
            notes.push(format!(
                "Expert context: {tokens} tokens. Long requests and tool results may not fit."
            ));
        }
        if let Some(limits) = &model.effective_limits {
            if let Some(provider) = &mut self.chat_provider {
                provider.default_max_tokens =
                    limits.direct_generation.min(u32::MAX as usize) as u32;
            }
            // Local profile details live on the power icon. Keep remote notices inline.
            if model.recipe == "cloud" && !limits.diagnostics.is_empty() {
                notes.push(limits.diagnostics.join("; "));
            }
        }
        self.composer_notice =
            (!notes.is_empty()).then(|| ComposerNotice::Profile(notes.join(" ")));
    }

    fn selected_runtime_profile(&self, reasoning_enabled: bool) -> Option<LemonadeRuntimeProfile> {
        let model = self.available_models.get(self.selected_model_idx)?;
        if model.recipe == "cloud" {
            return None;
        }
        let device = model.device_slot().map(str::to_owned);
        Some(
            LemonadeRuntimeProfile::new(
                model.model_id.clone(),
                reasoning_enabled,
                model.load_options.clone(),
            )
            .with_checkpoint(model.checkpoint.clone())
            .with_backend_profile(model.recipe.clone(), model.backend.clone(), device)
            .with_reasoning(
                if reasoning_enabled {
                    ReasoningPolicy::Enabled
                } else {
                    ReasoningPolicy::Disabled
                },
                self.reasoning_control,
                model.reasoning_capable,
            ),
        )
    }

    pub(crate) fn active_sampling(&self) -> Option<(LogicalModelId, bool)> {
        let model = self.available_models.get(self.selected_model_idx)?;
        Some((model.logical.clone()?, self.selected_reasoning_enabled()))
    }

    fn selected_reasoning_enabled(&self) -> bool {
        self.reasoning_enabled
            && self
                .available_models
                .get(self.selected_model_idx)
                .is_some_and(|model| model.reasoning_capable)
    }

    pub(crate) fn has_active_run(&self) -> bool {
        self.streaming
            || self
                .stream_completion
                .iter()
                .chain(&self.retired_runs)
                .any(|run| run.peek().is_none())
    }

    pub(crate) fn set_profile_pending(&mut self, pending: bool) {
        self.profile_pending = pending;
        if pending {
            self.supersede_profile_reload();
        }
    }

    pub(crate) fn model_switch_busy(&self) -> bool {
        self.has_active_run()
            || self.queued_send.is_some()
            || self.connecting
            || self.profile_pending
            || self.profile_reload_task.is_some()
    }

    fn controls_locked(&self) -> bool {
        self.profile_pending
            || assistant_controls_locked(
                self.streaming,
                self.connecting,
                &self.profile_reload_state,
            )
    }

    fn supersede_profile_reload(&mut self) {
        if let Some(previous) = self.profile_reload_task.take() {
            previous.cancellation.supersede();
            // Let the observer join the cancelled wait without publishing it.
            previous.observer.detach();
        }
    }

    /// Reload this session’s profile (for example, to change reasoning).
    fn reload_selected_profile(&mut self, cx: &mut Context<Self>) {
        if self.cpu_only || self.controls_locked() {
            return;
        }
        self.supersede_profile_reload();
        let Some(runtime) = self.runtime.clone() else {
            self.profile_reload_state = ProfileReloadState::Failed(
                "The Assistant runtime is not available. Reconnect and try again.".to_string(),
            );
            cx.notify();
            return;
        };
        let Some(profile) = self.selected_runtime_profile(self.selected_reasoning_enabled()) else {
            self.profile_reload_state = ProfileReloadState::Failed(
                "No Assistant model is selected. Choose one in Backend Settings.".to_string(),
            );
            cx.notify();
            return;
        };

        let assistant = self.assistant_mode != AssistantMode::Chat
            && self.agent.is_some()
            && self.available_models[self.selected_model_idx].tool_capable;
        self.toolbar_menu = None;
        self.profile_reload_state = ProfileReloadState::Reloading;
        let tokio_rt = self.tokio_rt.clone();
        cx.notify();

        let cancellation = CancellationToken::new();
        let parent = cancellation.clone();
        let observer = cx.spawn(async move |this, cx| {
            let token = parent.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    tokio_rt
                        .block_on(async {
                            if assistant {
                                runtime.acquire_assistant(&profile, &token).await
                            } else {
                                runtime.acquire_with_cancellation(&profile, &token).await
                            }
                        })
                        .map(drop)
                })
                .await;
            if parent.is_cancelled() {
                return;
            }
            this.update(cx, |view: &mut ChatPanel, cx| {
                view.profile_reload_task = None;
                view.profile_reload_state = match result {
                    Ok(_) => ProfileReloadState::Ready,
                    Err(error) => ProfileReloadState::Failed(format!(
                        "Could not load the selected Assistant model: {error:#}"
                    )),
                };
                cx.notify();
            })
            .ok();
        });
        self.profile_reload_task = Some(ProfileReload {
            cancellation,
            observer,
        });
    }

    /// Called from AppView once the graph, inference queue, and Lemonade URL
    /// are all available. Enables the agent tool-calling path.
    pub(crate) fn set_agent(&mut self, agent: GraphAgent) {
        if !self.cpu_only {
            self.agent = Some(self.bind_libraries(agent));
        }
    }

    // Macros belong to the world. The PDF library belongs to the profile,
    // including for local programs run without a chat model.
    fn bind_libraries(&self, mut agent: GraphAgent) -> Arc<GraphAgent> {
        agent.set_macros(self.macros.clone());
        if let Ok(paths) = u_forge_core::UserPaths::discover() {
            agent = agent.with_documents(paths.data_dir);
        }
        Arc::new(agent)
    }

    pub(crate) fn cancel_pending_demand(&mut self, cx: &mut Context<Self>) {
        // A profile Save must revoke even an in-flight remote tool loop.
        if (self.managed_demand && self.queued_send.is_some()) || self.stream_is_remote {
            self.stop_stream(cx);
        }
    }

    pub(crate) fn begin_capability_initialization(&mut self) {
        self.capabilities_loading = !self.cpu_only;
    }

    pub(crate) fn finish_capability_initialization(&mut self, cx: &mut Context<Self>) {
        self.capabilities_loading = false;
        cx.notify();
        let Some(queued) = self.queued_send.take() else {
            return;
        };
        if queued.cancellation.is_cancelled() {
            return;
        }
        // Check at release, not just at discovery: another send can be queued
        // while retrieval is activating, and a cold picker has no provider.
        if (self.managed_demand && queued.expected != self.demand_target)
            || queued.remote.as_ref() != self.chat_provider.as_ref().and_then(|p| p.remote_route())
        {
            queued.cancellation.cancel();
            self.apply_run_event(
                ChatRunEvent::Terminal(ChatRunTerminal::ProviderFailure(
                    "Assistant model changed. Message not sent. Check Backend Settings and retry."
                        .into(),
                )),
                cx,
            );
            return;
        }
        self.start_send_with_text(queued, cx);
    }

    /// Retire both send paths before rediscovery. Keep the shared runtime
    /// lease for same-connection refreshes, but never reuse the old profile
    /// if discovery fails: Connect retries with this session’s launch settings.
    pub(crate) fn begin_rediscovery(&mut self) {
        self.chat_provider = None;
        self.agent = None;
        self.available_models.clear();
        self.selected_model_idx = 0;

        self.supersede_profile_reload();
        self.profile_reload_state = ProfileReloadState::Ready;
        self.set_connecting(true);
    }

    pub(crate) fn set_connecting(&mut self, b: bool) {
        self.connecting = b;
        if b {
            self.composer_notice = None;
        }
    }

    pub(crate) fn set_connect_failed(&mut self, msg: &str) {
        self.connecting = false;
        self.composer_notice = Some(ComposerNotice::Error(msg.to_string()));
    }

    fn clear_reopen_notice(&mut self) {
        if matches!(self.composer_notice, Some(ComposerNotice::ReopenChat(_))) {
            self.composer_notice = None;
        }
    }

    fn reset_transcript(&mut self, cx: &mut App) {
        self.clear_reopen_notice();
        self.transcript
            .update(cx, |state, cx| state.reset(self.messages.len(), cx));
    }

    fn append_message(
        &mut self,
        msg: Entity<ChatMessageView>,
        cx: &mut App,
    ) -> Entity<ChatMessageView> {
        self.messages.push(msg.clone());
        self.transcript.update(cx, |state, cx| state.append(1, cx));
        msg
    }

    /// Push a plain text message (User/Assistant/Thinking) and return its handle.
    fn push_text_message(
        &mut self,
        role: ChatMessageRole,
        text: String,
        cx: &mut App,
    ) -> Entity<ChatMessageView> {
        let msg = cx.new(|cx| ChatMessageView::new_text(role, text, cx));
        self.append_message(msg, cx)
    }

    /// Push a tool-call message and return its handle.
    fn push_tool_call_message(
        &mut self,
        internal_id: String,
        name: String,
        args: String,
        cx: &mut Context<Self>,
    ) -> Entity<ChatMessageView> {
        let msg = cx.new(|cx| ChatMessageView::new_tool_call(internal_id, name, args, cx));
        self.append_message(msg, cx)
    }

    fn stop_stream(&mut self, cx: &mut Context<Self>) {
        if let Some(cancellation) = &self.stream_cancellation {
            cancellation.cancel();
        }
        // A queued send has no producer yet. Otherwise the pump observes the
        // joined outcome and persists after the guards have been released.
        if self.stream_task.is_none() {
            self.apply_run_event(ChatRunEvent::Terminal(ChatRunTerminal::Cancelled), cx);
        }
    }

    fn start_pending_assistant(&mut self, cx: &mut Context<Self>) {
        let message = self.push_text_message(
            ChatMessageRole::Assistant,
            "Preparing response…".to_string(),
            cx,
        );
        let pending_id = message.entity_id();
        self.pending_assistant = Some(message.clone());
        self.pending_animation_task = Some(cx.spawn(async move |this, cx| {
            let frames = [
                "Preparing response",
                "Preparing response.",
                "Preparing response..",
                "Preparing response…",
            ];
            let mut frame = 0usize;
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(350))
                    .await;
                let keep_running = this
                    .update(cx, |view: &mut ChatPanel, cx| {
                        let Some(pending) = view.pending_assistant.as_ref() else {
                            return false;
                        };
                        if pending.entity_id() != pending_id {
                            return false;
                        }
                        frame = (frame + 1) % frames.len();
                        message.update(cx, |message, cx| {
                            message.replace_text(frames[frame], cx);
                        });
                        true
                    })
                    .unwrap_or(false);
                if !keep_running {
                    return;
                }
            }
        }));
    }

    fn code_mode_unavailable(&self, assistant_mode: AssistantMode) -> bool {
        assistant_mode == AssistantMode::Code
            && (self.cpu_only
                || self.agent.is_none()
                || !self
                    .available_models
                    .get(self.selected_model_idx)
                    .is_some_and(|m| m.tool_capable))
    }

    fn can_retry(&self) -> bool {
        self.can_retry_mode(self.assistant_mode)
    }

    fn can_retry_mode(&self, mode: AssistantMode) -> bool {
        // Retrying replaces saved rows. Don't truncate them for a route
        // that cannot run a required script.
        !self.controls_locked()
            && !self.connecting
            && self.has_provider()
            && !self.code_mode_unavailable(mode)
            && !(mode == AssistantMode::Chat && self.cpu_only)
    }

    /// Re-run the user turn at or before `msg_entity_id`.
    /// If the clicked message is itself a User message, replays it directly.
    /// Otherwise walks backwards to find the nearest preceding User message.
    fn retry_message(&mut self, msg_entity_id: EntityId, cx: &mut Context<Self>) {
        let msg_idx = match self
            .messages
            .iter()
            .position(|m| m.entity_id() == msg_entity_id)
        {
            Some(idx) => idx,
            None => return,
        };

        let response = self.response_range(msg_idx, cx);
        let Some(user_idx) = response.start.checked_sub(1) else {
            return;
        };
        let user = self.messages[user_idx].read(cx);
        if user.role != ChatMessageRole::User {
            return;
        }
        let chat_world = user.chat.as_ref().map(|turn| turn.world);
        let mode = if chat_world.is_some() {
            AssistantMode::Chat
        } else {
            self.assistant_mode
        };
        if !self.can_retry_mode(mode) {
            return;
        }
        if let Some(world) = chat_world
            && self
                .workspace
                .as_ref()
                .and_then(|(graph, _)| graph.world_id().ok())
                != Some(world)
        {
            self.composer_notice = Some(ComposerNotice::Error(
                "Reopen the original universe to retry this Chat turn.".into(),
            ));
            cx.notify();
            return;
        }
        // Activation can still select a tool model. Refuse before replacing
        // any rows, without a terminal event that would save over the session.
        if mode != AssistantMode::Chat && user.mutation_run.is_none() && self.may_dispatch_agent() {
            self.composer_notice = Some(ComposerNotice::Error(
                "No original edit binding. Send a new message instead of retrying this turn."
                    .into(),
            ));
            cx.notify();
            return;
        }
        let user_text = user.text().to_string();
        let binding = if mode == AssistantMode::Chat {
            None
        } else {
            user.mutation_run.clone()
        };

        // Retry rebuilds the retained reports without their original row IDs.
        // Resolve pending pins while those rows are still intact, before we
        // truncate the transcript or start a new run.
        if let Some(store) = &self.history_store
            && let Err(error) = Self::commit_legacy_pins(store, &self.messages, cx)
        {
            tracing::warn!(%error, "Could not retain legacy citations before retry");
            self.composer_notice = Some(ComposerNotice::ReopenChat(
                "Could not confirm saved references. Reopen this chat before retrying.".into(),
            ));
            cx.notify();
            return;
        }

        // A retry replaces the answer, not writes that already happened. Keep
        // only this turn's host reports, never a later user's or macro's.
        let mut earlier = citations::RetryHistory::default();
        earlier.chat_world = chat_world;
        for row in &self.messages[response] {
            earlier.remember(row.read(cx));
        }
        self.messages.truncate(user_idx);
        self.reset_transcript(cx);

        self.send_turn(user_text, Ok(binding), None, earlier, cx);
    }

    /// Send the current input. Routes to the agent loop when an agent is
    /// available, otherwise falls back to direct LLM streaming.
    fn do_send(&mut self, cx: &mut Context<Self>) {
        if self.input_field.read(cx).is_composing(cx)
            || self.profile_pending
            || self.connecting
            || self.profile_reload_state.is_reloading()
            || self.streaming
        {
            return;
        }
        if !self.has_provider() && !self.managed_demand {
            if !self.cpu_only {
                cx.emit(ConnectRequested);
            }
            return;
        }
        let text = self.input_field.read(cx).value(cx).trim().to_string();
        if text.is_empty() {
            return;
        }
        self.input_field.update(cx, |field, cx| {
            field.set_content("", cx);
        });
        self.send_with_text(text, cx);
    }

    fn may_dispatch_agent(&self) -> bool {
        !self.cpu_only
            && (self.managed_demand
                || self.capabilities_loading
                || (self.agent.is_some()
                    && self
                        .available_models
                        .get(self.selected_model_idx)
                        .is_some_and(|m| m.tool_capable)))
    }

    fn send_with_text(&mut self, text: String, cx: &mut Context<Self>) {
        // Capture before any queued model discovery. A retry never reads the picker.
        let binding = self
            .workspace
            .as_ref()
            .filter(|_| self.assistant_mode != AssistantMode::Chat && self.may_dispatch_agent())
            .map(|(graph, selection)| {
                graph.begin_mutation_run(selection.read(cx).selected_node_id, true)
            })
            .transpose();
        self.send_turn(text, binding, None, Default::default(), cx);
    }

    fn turn_history(&self, cx: &App) -> Vec<HistoryMessage> {
        self.messages
            .iter()
            .filter_map(|message| {
                let message = message.read(cx);
                match message.role {
                    ChatMessageRole::User => Some(HistoryMessage {
                        role: "user".to_string(),
                        content: message.text().to_string(),
                    }),
                    ChatMessageRole::Assistant => Some(HistoryMessage {
                        role: "assistant".to_string(),
                        content: message.text().to_string(),
                    }),
                    _ => None,
                }
            })
            .collect()
    }

    fn send_turn(
        &mut self,
        text: String,
        binding: anyhow::Result<Option<MutationRun>>,
        script: Option<(Arc<GraphAgent>, ScriptMacro)>,
        earlier: citations::RetryHistory,
        cx: &mut Context<Self>,
    ) {
        self.history_dropdown_open = false;
        self.toolbar_menu = None;
        if let Some(previous) = self.stream_cancellation.take() {
            previous.supersede();
            self.retired_runs.retain(|run| run.peek().is_none());
            self.retired_runs.extend(self.stream_completion.take());
            if let Some(observer) = self.stream_task.take() {
                observer.detach();
            }
            self.apply_run_event(ChatRunEvent::Terminal(ChatRunTerminal::Superseded), cx);
        }
        self.run_reducer.begin();
        let cancellation = CancellationToken::new();
        self.stream_cancellation = Some(cancellation.clone());
        // Only a model turn needs the conversation preceding the new row.
        let (role, history) = if script.is_some() {
            (ChatMessageRole::Macro, Vec::new())
        } else {
            (ChatMessageRole::User, self.turn_history(cx))
        };
        let user = self.push_text_message(role, text.clone(), cx);
        let assistant_mode = if earlier.chat_world.is_some() {
            AssistantMode::Chat
        } else {
            self.assistant_mode
        };
        // Saving the replacement prompt rewrites the entire session, including
        // prior saves and their citation pins, even for a read-only Chat retry.
        for (report, citations) in self.run_reducer.evidence.retry(earlier) {
            let row = cx.new(|cx| {
                let mut row = ChatMessageView::new_recovery(report, cx);
                row.citations = citations;
                row
            });
            self.append_message(row, cx);
        }
        if script.is_none() && assistant_mode == AssistantMode::Chat {
            let Some(world) = self
                .workspace
                .as_ref()
                .and_then(|(graph, _)| graph.world_id().ok())
            else {
                self.apply_run_event(
                    ChatRunEvent::Terminal(ChatRunTerminal::AgentFailure(
                        "Best Match needs an open universe.".into(),
                    )),
                    cx,
                );
                return;
            };
            self.run_reducer.turn_world = Some(world);
            user.update(cx, |row, _| {
                row.chat = Some(crate::chat_history::ChatTurn {
                    world,
                    context: None,
                })
            });
            self.save_current_session(cx);
        }
        let binding = match binding {
            Ok(binding) => binding,
            Err(error) => {
                self.apply_run_event(
                    ChatRunEvent::Terminal(ChatRunTerminal::AgentFailure(format!(
                        "Cannot bind selection: {error}. Select again and send a new message."
                    ))),
                    cx,
                );
                return;
            }
        };
        if let Some(run) = &binding {
            self.run_reducer.turn_world = Some(run.world_id());
            user.update(cx, |message, _| message.mutation_run = Some(run.clone()));
            // Persist the retry key before a tool can commit, not after delivery.
            if !self.save_current_session(cx) {
                self.apply_run_event(
                    ChatRunEvent::Terminal(ChatRunTerminal::AgentFailure(
                        "Cannot save retry identity. Check chat history storage before editing."
                            .into(),
                    )),
                    cx,
                );
                return;
            }
        }
        self.start_pending_assistant(cx);
        self.streaming = true;
        cx.notify();

        // A saved program uses the bound world, never the answer-model queue.
        if let Some((agent, script)) = script {
            let Some(run) = binding else {
                self.apply_run_event(
                    ChatRunEvent::Terminal(ChatRunTerminal::AgentFailure(
                        "Cannot run a macro without a universe binding.".into(),
                    )),
                    cx,
                );
                return;
            };
            let entered = self.tokio_rt.enter();
            let (handle, report) = agent.start_macro_reported(
                ChatRunContext {
                    profile: None,
                    cancellation,
                },
                run,
                script,
            );
            drop(entered);
            self.observe_run(handle, Some(report), cx);
            return;
        }
        let remote = self
            .chat_provider
            .as_ref()
            .and_then(|p| p.remote_route())
            .cloned();
        self.stream_is_remote = remote.is_some();

        // A settings save during discovery applies to the next send or retry.
        let send = QueuedSend {
            thinking_requested: self.reasoning_enabled,
            assistant_mode,
            request_config: self.request_config.clone(),
            binding,
            expected: self.demand_target.clone(),
            remote,
            text,
            history,
            cancellation,
        };
        if self.capabilities_loading || self.managed_demand {
            if self.managed_demand && !self.capabilities_loading {
                cx.emit(ChatDemand);
            }
            self.queued_send = Some(send);
            return;
        }

        self.start_send_with_text(send, cx);
    }

    fn start_send_with_text(&mut self, send: QueuedSend, cx: &mut Context<Self>) {
        let QueuedSend {
            thinking_requested,
            assistant_mode,
            request_config,
            text,
            history,
            cancellation,
            binding,
            ..
        } = send;
        if self.code_mode_unavailable(assistant_mode) {
            self.apply_run_event(
                ChatRunEvent::Terminal(ChatRunTerminal::AgentFailure(
                    "Code mode requires a tool-capable Assistant. Select a model with tool calling or save Tool or Hybrid mode in Application Settings.".into(),
                )),
                cx,
            );
            return;
        }
        let chat = request_config.as_ref().map(|config| &config.chat);
        let system_prompt = chat.map_or(self.system_prompt.as_str(), |chat| {
            chat.system_prompt.as_str()
        });
        let mut selected = self.available_models.get(self.selected_model_idx).cloned();
        // Auto may resolve after acceptance. Match the actual capability, but
        // read both the preference and overrides from that accepted send.
        let thinking = thinking_requested && selected.as_ref().is_some_and(|m| m.reasoning_capable);
        let sampling = selected
            .as_ref()
            .and_then(|m| m.logical.as_ref())
            .zip(chat)
            .map(|(id, chat)| chat.sampling.get(id, thinking))
            .unwrap_or_default();
        if let (Some(model), Some(chat)) = (&mut selected, chat) {
            model.apply_request_settings(chat);
        }
        let chat_only = assistant_mode == AssistantMode::Chat;
        if chat_only
            && (self.cpu_only
                || selected.is_none()
                || !self.workspace.as_ref().is_some_and(|(graph, _)| {
                    self.agent
                        .as_ref()
                        .is_some_and(|agent| agent.uses_graph(graph))
                        && graph.world_id().ok() == self.run_reducer.turn_world
                }))
        {
            self.apply_run_event(ChatRunEvent::Terminal(ChatRunTerminal::AgentFailure(
                "Chat needs a Lemonade Assistant connected to this universe. Reconnect and retry.".into()
            )), cx);
            return;
        }
        if self.cpu_only {
            let terminal = match &self.cpu_chat {
                Some(chat) => {
                    match chat.start_run(
                        Self::direct_request(
                            text,
                            history,
                            selected,
                            system_prompt,
                            thinking,
                            sampling,
                        )
                        .unprofiled(),
                        cancellation,
                    ) {
                        Ok(handle) => {
                            self.observe_run(handle, None, cx);
                            return;
                        }
                        Err(error) => ChatRunTerminal::from(Err(
                            u_forge_core::lemonade::ChatRunError::Interrupted(error),
                        )),
                    }
                }
                None => ChatRunTerminal::Unavailable,
            };
            self.apply_run_event(ChatRunEvent::Terminal(terminal), cx);
            return; // No legacy or Rig fallback, including retries.
        }
        let context = ChatRunContext {
            profile: self
                .runtime
                .clone()
                .zip(self.selected_runtime_profile(thinking)),
            cancellation,
        };
        let runtime = self.tokio_rt.clone();
        let _entered = runtime.enter();
        if let (Some(agent), Some(model)) = (
            &self.agent,
            selected.as_ref().filter(|m| chat_only || m.tool_capable),
        ) {
            // Use the accepted send's snapshot even if discovery or a later
            // Save replaced the installed agent or active profile.
            let mut agent = agent.clone();
            let mut params = model.agent_params(assistant_mode, sampling);
            if chat_only {
                // Discovery may have retired graph retrieval while leaving
                // the answer route connected. Match the Search panel at release.
                Arc::make_mut(&mut agent)
                    .set_graph_queues(self.library_standard.clone(), self.macro_hq.clone());
            }
            if let Some(chat) = chat {
                Arc::make_mut(&mut agent).set_search_config(chat.into());
                params.system_prompt = Some(chat.system_prompt.clone());
                params.max_tool_turns = chat.max_tool_turns;
                params.budget.repeated_call_limit = chat.agent.repeated_call_limit;
            }
            let request = AgentRunRequest {
                model_id: model.model_id.clone(),
                prompt: text,
                history,
                reasoning: if thinking {
                    ReasoningPolicy::Enabled
                } else {
                    ReasoningPolicy::Disabled
                },
                params,
                context,
            };
            if chat_only {
                let handle = agent.start_with_provider(request, self.chat_provider.clone());
                self.observe_run(handle, None, cx);
            } else if let Some(binding) = binding {
                let (handle, report) =
                    agent.start_bound_reported(request, self.chat_provider.clone(), binding);
                self.observe_run(handle, Some(report), cx);
            } else {
                self.apply_run_event(ChatRunEvent::Terminal(ChatRunTerminal::AgentFailure("No original edit binding. Send a new message instead of retrying this turn.".into())),cx);
            }
        } else if let Some(provider) = &self.chat_provider {
            let handle =
                Self::direct_request(text, history, selected, system_prompt, thinking, sampling)
                    .start(provider, context);
            self.observe_run(handle, None, cx);
        } else {
            self.apply_run_event(ChatRunEvent::Terminal(ChatRunTerminal::Unavailable), cx);
        }
    }

    #[cfg(test)]
    pub(crate) fn send_cpu_test_message(
        &mut self,
        text: &str,
        cx: &mut Context<Self>,
    ) -> ChatRunCompletion {
        self.input_field
            .update(cx, |field, cx| field.set_content(text, cx));
        self.do_send(cx);
        self.stream_completion
            .clone()
            .expect("desktop did not start a chat run")
    }

    fn direct_request(
        text: String,
        history: Vec<HistoryMessage>,
        selected_model: Option<AvailableModel>,
        system_prompt: &str,
        thinking: bool,
        sampling: SamplingOverrides,
    ) -> DirectTurn {
        let active_context = selected_model
            .as_ref()
            .and_then(|model| model.effective_limits.as_ref())
            .map_or(usize::MAX, |limits| limits.context);
        // Determine model override if user selected a different model.
        let mut req = ChatRequest::new(Vec::new())
            .with_thinking(thinking)
            .with_sampling(&sampling);
        if let Some(model) = selected_model {
            req = req.with_model(model.model_id);
            req.stop = model.generation.stop;
            if let Some(limits) = model.effective_limits {
                req = req.with_max_tokens(limits.direct_generation.min(u32::MAX as usize) as u32);
            }
        }

        DirectTurn {
            request: req,
            text,
            history,
            system: system_prompt.to_owned(),
            context: active_context,
        }
    }

    fn observe_run(
        &mut self,
        handle: ChatRunHandle,
        report: Option<u_forge_agent::WriteReportHandle>,
        cx: &mut Context<Self>,
    ) {
        let ChatRunHandle {
            mut events,
            completion,
            cancellation,
        } = handle;
        self.stream_completion = Some(completion.clone());
        let report = report.map(|handle| {
            recovery::resolve(
                handle,
                self.tokio_rt.clone(),
                self.workspace.as_ref().map(|(graph, _)| graph.clone()),
            )
        });
        self.stream_report = report.clone();
        let generation = self.run_reducer.generation;
        #[cfg(test)]
        let gate = self.observer_gate.take();
        self.stream_task = Some(cx.spawn(async move |this, cx| {
            #[cfg(test)]
            if let Some(gate) = gate {
                let _ = gate.await;
            }
            while let Some(event) = events.recv().await {
                // Stop suppresses buffered answer data, not the record of a
                // dispatched request. Generation and world checks still apply.
                if let Some(event) = ChatRunEvent::from_producer(event)
                    && (!cancellation.is_cancelled()
                        || matches!(event, ChatRunEvent::ContextUsed(_)))
                {
                    this.update(cx, |view, cx| {
                        view.apply_generation_event(generation, event, cx);
                    })
                    .ok();
                }
            }
            let result = completion.await;
            let recovery = match report {
                Some(report) => Some(report.await),
                None => None,
            };
            // Stop can arrive after producer exit but before buffered events
            // are presented. Buffered answer data was discarded intentionally.
            let terminal = ChatRunTerminal::from(
                cancellation
                    .check_cancelled()
                    .map_err(u_forge_core::lemonade::ChatRunError::Interrupted)
                    .and(result),
            );
            this.update(cx, |view, cx| {
                view.apply_generation_event(
                    generation,
                    ChatRunEvent::joined(terminal, recovery),
                    cx,
                );
                // A detached, superseded observer can be the last producer to join.
                if view.profile_pending {
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// Label for the currently selected model (or a placeholder).
    /// The profile installed in the Assistant, not a claim of residency.
    pub(crate) fn selected_chat_route(&self) -> Option<String> {
        let model = self.available_models.get(self.selected_model_idx)?;
        let device = if model.recipe == "gufo" {
            "GPU + XDNA NPU"
        } else {
            model.device_label()
        };
        Some(format!("{device} · {}", model.model_id))
    }

    /// Keep remote status visible even when execution details are collapsed.
    pub(crate) fn selected_chat_name(&self) -> Option<String> {
        let model = self.available_models.get(self.selected_model_idx)?;
        let name = model.display_name();
        Some(if model.recipe == "cloud" {
            format!("Remote · {name}")
        } else {
            name
        })
    }

    pub(crate) fn selected_chat_details(&self) -> Option<String> {
        let model = self.available_models.get(self.selected_model_idx)?;
        Some(format!(
            "{} / {}",
            model.recipe,
            model
                .backend
                .as_deref()
                .unwrap_or_else(|| model.device_label())
        ))
    }

    fn selected_model_label(&self) -> String {
        if self.available_models.is_empty() {
            return "No models".to_string();
        }
        self.available_models[self.selected_model_idx].picker_label()
    }
}

impl Focusable for ChatPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

#[cfg(test)]
fn row_bounds(cx: &mut gpui::VisualTestContext, ix: usize) -> Option<gpui::Bounds<Pixels>> {
    cx.update(|window, _| {
        gpui::base::test_support::find(window, &[], &("msg-row", ix).into()).map(|row| row.bounds())
    })
}

#[cfg(test)]
mod markdown_tests;

#[cfg(test)]
mod tests {
    use gpui::{Modifiers, TestAppContext};

    use super::*;

    impl ChatPanel {
        pub(crate) fn last_test_message<'a>(&self, cx: &'a App) -> &'a str {
            self.messages.last().unwrap().read(cx).text()
        }

        pub(crate) fn test_completion(&self) -> Option<ChatRunCompletion> {
            self.stream_completion.clone()
        }

        // Accept through the composer and inspect the actual queued request
        // before any provider can run.
        pub(crate) fn capture_test_send(&mut self, cx: &mut Context<Self>) -> Arc<AppConfig> {
            self.begin_capability_initialization();
            self.queue_startup_turn(cx);
            let captured = self
                .queued_send
                .as_ref()
                .unwrap()
                .request_config
                .clone()
                .unwrap();
            self.stop_stream(cx);
            self.finish_capability_initialization(cx);
            captured
        }

        pub(crate) fn queue_startup_turn(&mut self, cx: &mut Context<Self>) {
            self.input_field
                .update(cx, |field, cx| field.set_content("Hello", cx));
            self.do_send(cx);
            assert!(self.queued_send.is_some());
            assert!(self.stream_completion.is_none());
        }

        pub(crate) fn assert_startup_dispatch(&mut self, dispatched: bool, cx: &mut Context<Self>) {
            assert!(self.queued_send.is_none());
            assert_eq!(self.stream_completion.is_some(), dispatched);
            assert_eq!(self.has_active_run(), dispatched);
            // Join before GPUI polls the observer: a Tokio wake on a different
            // thread would violate the deterministic test scheduler.
            self.shutdown_run(cx);
        }

        pub(crate) fn assert_profile_drain(&mut self, stop: bool, cx: &mut Context<Self>) {
            assert!(self.profile_pending);
            assert!(!self.can_retry());
            self.input_field
                .update(cx, |field, cx| field.set_content("unsent", cx));
            self.do_send(cx);
            assert_eq!(self.input_field.read(cx).value(cx), "unsent");
            if stop {
                self.stop_stream(cx);
            }
        }

        pub(crate) fn assert_send_and_retry_blocked(
            &mut self,
            connecting: bool,
            cx: &mut Context<Self>,
        ) {
            assert_eq!(self.connecting, connecting);
            assert!(!self.has_provider());
            let user = self.push_text_message(ChatMessageRole::User, "old turn".into(), cx);
            let reply = self.push_text_message(ChatMessageRole::Assistant, "old answer".into(), cx);
            self.retry_message(user.entity_id(), cx);
            assert_eq!(self.messages.last(), Some(&reply));
            self.input_field
                .update(cx, |field, cx| field.set_content("unsent", cx));
            self.do_send(cx);
            assert_eq!(self.input_field.read(cx).value(cx), "unsent");
            assert!(!self.has_active_run());
        }
    }

    #[tokio::test]
    async fn direct_history_uses_the_activated_per_request_window() {
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            direct_history_exchange(),
        )
        .await
        .unwrap();
    }

    async fn direct_history_exchange() {
        use tokio::{io::AsyncWriteExt, net::TcpListener};
        use u_forge_core::lemonade::{LemonadeConnection, model_fixture};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let connection = Arc::new(LemonadeConnection::external(&url).unwrap());
        let provider = LemonadeChatProvider::from_connection(connection.clone(), "model");
        let runtime = Arc::new(LemonadeRuntime::from_connection(connection));
        let profile = LemonadeRuntimeProfile::new("model", false, Default::default())
            .with_backend_profile("gufo", None, None);
        let mut selected = picker_test_model("model");
        selected.effective_limits = Some(EffectiveChatLimits {
            load_context: None,
            context: 131072,
            direct_generation: 1024,
            agent_generation: 1024,
            diagnostics: vec![],
        });
        let history = [
            ("user", "What did the ledger say?".into()),
            ("assistant", " payment".repeat(12000)),
            ("user", "Who owes the ferry crew?".into()),
            ("assistant", "Baron Roland owes three months of pay.".into()),
        ]
        .into_iter()
        .map(|(role, content)| HistoryMessage {
            role: role.into(),
            content,
        })
        .collect();
        let system = "Speak as the ferryman.";
        let current = "What would get the ferry running again?";
        let request = ChatPanel::direct_request(
            current.into(),
            history,
            Some(selected),
            system,
            false,
            Default::default(),
        );
        let context = ChatRunContext {
            profile: Some((runtime, profile)),
            cancellation: Default::default(),
        };
        let run = request.start(&provider, context);
        let socket = model_fixture::accept(&listener, |path| {
            if path == "/v1/health" {
                return Some(serde_json::json!({"status":"ok","all_models_loaded":[{
                    "model_name":"model","recipe":"gufo","recipe_options":{"ctx_size":24576},
                    "parallel":{"requests":3,"kv":"per_request","context_tokens":8192}
                }]}));
            }
            model_fixture::direct(path, "gufo", "chat")
        })
        .await;
        let (mut socket, body) = model_fixture::read_request(socket, "/v1/chat/completions").await;
        let end = "data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{end}",end.len()).as_bytes()).await.unwrap();
        run.completion.await.unwrap();
        let messages = body["messages"].as_array().unwrap();
        let cost = u_forge_agent::count_tokens(&body["messages"].to_string());
        assert!(
            cost + 1024 <= 8192,
            "sent {cost} input tokens plus 1024 generation"
        );
        assert_eq!(body["max_completion_tokens"], 1024);
        assert_eq!(messages.len(), 5);
        assert_eq!(messages[0]["content"], system);
        assert_eq!(
            messages[1]["content"],
            u_forge_core::lemonade::chat::HISTORY_OMISSION_NOTICE
        );
        assert_eq!(messages[2]["content"], "Who owes the ferry crew?");
        assert_eq!(
            messages[3]["content"],
            "Baron Roland owes three months of pay."
        );
        assert_eq!(messages[4]["content"], current);
    }

    pub(super) fn picker_test_model(model_id: &str) -> AvailableModel {
        AvailableModel {
            base_name: None,
            model_id: model_id.into(),
            checkpoint: "checkpoint".into(),
            recipe: "llamacpp".into(),
            backend: Some("vulkan".into()),
            load_options: ModelLoadOptions::default(),
            tool_capable: true,
            reasoning_capable: true,
            logical: None,
            generation: ChatDeviceConfig::default(),
            effective_limits: None,
            max_tool_turns: 5,
            agent_budget: EffectiveAgentBudget::default(),
        }
    }

    #[test]
    fn provider_refresh_retains_runtime_for_the_same_connection() {
        let connection = Arc::new(
            u_forge_core::lemonade::LemonadeConnection::external("http://127.0.0.1:1/v1").unwrap(),
        );
        let current = Arc::new(LemonadeRuntime::from_connection(connection.clone()));
        let replacement = Arc::new(LemonadeRuntime::from_connection(connection));

        let retained = runtime_for_provider_refresh(Some(&current), replacement);

        assert!(Arc::ptr_eq(&retained, &current));

        let other_connection = Arc::new(
            u_forge_core::lemonade::LemonadeConnection::external("http://127.0.0.1:2/v1").unwrap(),
        );
        let other = Arc::new(LemonadeRuntime::from_connection(other_connection));
        let replaced = runtime_for_provider_refresh(Some(&current), other.clone());

        assert!(Arc::ptr_eq(&replaced, &other));
    }

    // GPUI's default TestAppContext uses a no-op text system. Exercise Linux's
    // real shaper and report wall time without a machine-dependent CI limit.
    #[cfg(target_os = "linux")]
    #[test]
    fn cold_chat_scroll_back() {
        const SPACERS: usize = 40;
        let platform = gpui::platform::current_platform(true);
        let mut app = TestAppContext::build_with_text_system(
            gpui::TestDispatcher::new(0),
            None,
            platform.text_system(),
        );
        app.update(UiTheme::init);
        let dir = tempfile::tempdir().unwrap();
        let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
        let panel = app.new(|cx| {
            let mut panel = ChatPanel::new("Test".into(), dir.path(), runtime, false, cx);
            // Distinct lines prevent cross-message hits in GPUI's layout cache.
            for message in 0..10 {
                if message < 5 {
                    let text = (0..87)
                        .map(|i| format!("{message}:{i} The road winds through the old forest.\n"))
                        .collect();
                    panel.push_text_message(ChatMessageRole::Assistant, text, cx);
                } else {
                    let text: String = (0..20)
                        .map(|i| format!("# Road {message}:{i} 🧙\n\nThe **old forest** is quiet.\n\n- Inspect the tracks\n- Search the *ruins*\n\n> No campfires\n\n| Roll | Encounter |\n|---|---|\n| 1 | A white stag passes |\n\n```text\n    Distance = {i} leagues\n```\n\n"))
                        .collect();
                    assert!(text.len() > 4096);
                    let row = panel.push_text_message(ChatMessageRole::Assistant, text, cx);
                    row.update(cx, |row, cx| row.finish_answer(row.text().len(), cx));
                }
                // Separate the large rows by more than the viewport and overdraw.
                for i in 0..SPACERS {
                    panel.push_text_message(ChatMessageRole::User, format!("Next {i}"), cx);
                }
            }
            panel
        });
        let (_, cx) =
            app.add_window_view(|window, cx| gpui::component::Root::new(panel.clone(), window, cx));
        let list = cx.update(|_, app| panel.read(app).transcript.clone());
        let redraw = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        };
        for item_ix in (0..list.read_with(cx, |state, _| state.item_count())).step_by(SPACERS + 1) {
            let offset = gpui::ListOffset {
                item_ix,
                offset_in_item: px(0.),
            };
            assert!(row_bounds(cx, item_ix).is_none());
            let markdown = item_ix >= 5 * (SPACERS + 1);
            let row = panel.read_with(cx, |panel, _| panel.messages[item_ix].clone());
            assert!(row.read_with(cx, |row, _| row.document().is_none()));
            let start = Instant::now();
            assert!(list.update(cx, |state, cx| state.scroll_to_offset(offset, cx)));
            redraw(cx);
            redraw(cx); // Apply the body height measured during the first prepaint.
            let cold = start.elapsed();
            let height = row_bounds(cx, item_ix).unwrap().size.height;
            let viewport = cx.update(|window, _| {
                gpui::base::test_support::find(window, &[], &"chat-messages".into())
                    .unwrap()
                    .bounds()
            });
            assert!(height > viewport.size.height);

            let document = row.read_with(cx, |row, cx| {
                let document = row.document();
                if markdown {
                    let state = document.as_ref().unwrap().read(cx);
                    assert!(!state.is_parsing());
                    assert_eq!(state.rendered_text().source(), row.text());
                }
                document
            });
            list.update(cx, |state, cx| state.scroll_to_end(cx));
            redraw(cx);
            assert!(row_bounds(cx, item_ix).is_none());
            let start = Instant::now();
            assert!(list.update(cx, |state, cx| state.scroll_to_offset(offset, cx)));
            redraw(cx);
            let kind = if markdown { "Markdown" } else { "plain" };
            eprintln!(
                "{kind} first reveal: {cold:?}, scroll-back: {:?}",
                start.elapsed()
            );
            assert_eq!(document, row.read_with(cx, |row, _| row.document()));
            assert_eq!(row_bounds(cx, item_ix).unwrap().size.height, height);
        }
        app.quit();
    }

    fn assistant_controls(
        cx: &mut TestAppContext,
    ) -> (
        tempfile::TempDir,
        Entity<ChatPanel>,
        &mut gpui::VisualTestContext,
    ) {
        cx.update(UiTheme::init);
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().to_path_buf();
        let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
        let panel = cx.new(move |cx| {
            let mut panel = ChatPanel::new("Test assistant".into(), &db_path, runtime, false, cx);
            panel.available_models = vec![picker_test_model("publisher/Gemma-4-E4B-it-GGUF")];
            panel.chat_provider = Some(LemonadeChatProvider::new(
                "http://127.0.0.1:1/v1",
                "Gemma-4-E4B-it-GGUF",
            ));
            panel
        });
        let (_, cx) =
            cx.add_window_view(|window, cx| gpui::component::Root::new(panel.clone(), window, cx));
        cx.run_until_parked();
        (temp_dir, panel, cx)
    }

    fn control(
        cx: &mut gpui::VisualTestContext,
        label: &str,
    ) -> gpui::base::test_support::ElementSnapshot {
        cx.update(|window, _| {
            gpui::base::test_support::snapshots(window)
                .into_iter()
                .find(|el| el.label() == Some(label))
                .unwrap_or_else(|| panic!("missing {label}"))
        })
    }

    fn activate_by_keyboard(cx: &mut gpui::VisualTestContext, label: &str) {
        for _ in 0..16 {
            if control(cx, label).focused() == Some(true) {
                break;
            }
            cx.simulate_keystrokes("tab");
        }
        assert_eq!(control(cx, label).focused(), Some(true));
        cx.simulate_keystrokes("space");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn thinking_preserves_preference_while_locked_or_unsupported(cx: &mut TestAppContext) {
        let (_dir, panel, cx) = assistant_controls(cx);
        panel.update(cx, |p, cx| {
            p.profile_reload_state = ProfileReloadState::Failed("retry".into());
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(control(cx, "Use thinking").checked(), Some(true));
        activate_by_keyboard(cx, "Use thinking");
        assert_eq!(control(cx, "Use thinking").checked(), Some(false));
        panel.read_with(cx, |p, _| {
            assert!(!p.selected_reasoning_enabled());
            assert_eq!(p.profile_reload_state, ProfileReloadState::Ready);
        });
        crate::ui::click_control(cx, "Use thinking");
        assert!(panel.read_with(cx, |p, _| p.selected_reasoning_enabled()));
        for (cpu, streaming, pending, capable) in [
            (false, true, false, true),
            (false, false, true, true),
            (false, false, false, false),
            (true, false, false, true),
        ] {
            panel.update(cx, |p, cx| {
                p.cpu_only = cpu;
                p.streaming = streaming;
                p.profile_pending = pending;
                p.available_models[0].reasoning_capable = capable;
                cx.notify();
            });
            cx.run_until_parked();
            assert_eq!(control(cx, "Use thinking").disabled(), Some(true));
            assert_eq!(control(cx, "Use thinking").checked(), Some(!cpu && capable));
            crate::ui::click_control(cx, "Use thinking");
            assert!(panel.read_with(cx, |p, _| p.reasoning_enabled));
        }
    }

    #[gpui::test]
    fn history_trigger_and_delete_do_not_load_a_conversation(cx: &mut TestAppContext) {
        let (_dir, panel, cx) = assistant_controls(cx);
        cx.simulate_resize(gpui::size(px(300.), px(600.)));
        panel.update(cx, |p, cx| {
            let prompt = "Who holds the night watch at the Drowned Observatory?";
            p.push_text_message(ChatMessageRole::User, prompt.into(), cx);
            p.new_session(cx);
        });
        cx.run_until_parked();
        let history = "Conversation history: New Chat";
        activate_by_keyboard(cx, history);
        assert_eq!(control(cx, history).expanded(), Some(true));
        assert!(control(cx, "Delete conversation").bounds().right() <= px(300.));
        crate::ui::click_control(cx, "Delete conversation");
        panel.read_with(cx, |p, _| {
            assert!(p.session_list.is_empty());
            assert!(p.current_session_id.is_none());
            assert!(p.history_dropdown_open);
        });
        crate::ui::click_control(cx, history);
        assert_eq!(control(cx, history).expanded(), Some(false));
        panel.update(cx, |p, cx| {
            p.profile_pending = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(control(cx, history).disabled(), Some(true));
        crate::ui::click_control(cx, history);
        assert!(!panel.read_with(cx, |p, _| p.history_dropdown_open));
    }

    #[gpui::test]
    fn history_rows_load_by_id_and_guard_busy_actions(cx: &mut TestAppContext) {
        let (_dir, panel, cx) = assistant_controls(cx);
        let title = "Same title";
        let load = "Load conversation: Same title";
        let history = "Conversation history: Same title";
        let rows = |cx: &mut gpui::VisualTestContext, label: &str| {
            cx.update(|window, _| {
                let mut rows = gpui::base::test_support::snapshots(window)
                    .into_iter()
                    .filter(|el| el.label() == Some(label))
                    .collect::<Vec<_>>();
                rows.sort_by_key(|row| row.bounds().origin.y);
                rows
            })
        };
        panel.update(cx, |p, cx| {
            for _ in 0..2 {
                p.push_text_message(ChatMessageRole::User, title.into(), cx);
                p.new_session(cx);
            }
        });
        cx.run_until_parked();
        crate::ui::click_control(cx, "Conversation history: New Chat");
        let ids = panel.read_with(cx, |p, _| {
            p.session_list
                .iter()
                .map(|s| s.id.clone())
                .collect::<Vec<_>>()
        });
        let items = rows(cx, title);
        assert_eq!(items.len(), 2);
        assert!(
            items
                .iter()
                .all(|r| r.role() == Some(gpui::Role::ListItem) && r.selected() == Some(false))
        );
        let second = rows(cx, load)[1].bounds().center();
        cx.simulate_mouse_move(second, None, Default::default());
        cx.run_until_parked();
        assert!(panel.read_with(cx, |p, _| p.current_session_id.is_none()));
        cx.simulate_click(second, Default::default());
        cx.run_until_parked();
        panel.read_with(cx, |p, _| {
            assert_eq!(p.current_session_id.as_ref(), Some(&ids[1]));
            assert!(!p.history_dropdown_open);
        });
        crate::ui::click_control(cx, history);
        assert_eq!(rows(cx, title)[1].selected(), Some(true));
        for streaming in [false, true] {
            panel.update(cx, |p, cx| {
                p.profile_pending = !streaming;
                p.streaming = streaming;
                cx.notify();
            });
            cx.run_until_parked();
            let first = &rows(cx, load)[0];
            assert_eq!(first.disabled(), Some(true));
            cx.simulate_click(first.bounds().center(), Default::default());
            cx.run_until_parked();
            if streaming {
                let delete = rows(cx, "Delete conversation");
                assert_ne!(delete[0].disabled(), Some(true));
                assert_eq!(delete[1].disabled(), Some(true));
                cx.simulate_click(delete[1].bounds().center(), Default::default());
                cx.run_until_parked();
            }
            panel.read_with(cx, |p, _| {
                assert_eq!(p.current_session_id.as_ref(), Some(&ids[1]));
                assert_eq!(p.session_list.len(), 2);
                assert!(p.history_dropdown_open);
            });
        }
        panel.update(cx, |p, cx| {
            p.streaming = false;
            cx.notify();
        });
        cx.run_until_parked();
        for _ in 0..16 {
            if rows(cx, load)[0].focused() == Some(true) {
                break;
            }
            cx.simulate_keystrokes("tab");
        }
        assert_eq!(rows(cx, load)[0].focused(), Some(true));
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
        panel.read_with(cx, |p, _| {
            assert_eq!(p.current_session_id.as_ref(), Some(&ids[0]));
            assert!(!p.history_dropdown_open);
        });
    }

    #[gpui::test]
    fn model_selector_never_activates_an_unreviewed_profile(cx: &mut TestAppContext) {
        let (tx, requests) = std::sync::mpsc::channel();
        cx.update(|cx| {
            cx.on_action(move |_: &crate::actions::OpenLemonadeSetup, _| tx.send(()).unwrap());
        });
        let (_dir, panel, cx) = assistant_controls(cx);
        let name = panel.read_with(cx, |p, _| format!("Model: {}", p.selected_model_label()));
        assert_eq!(control(cx, &name).role(), Some(gpui::Role::Button));
        activate_by_keyboard(cx, &name);
        assert_eq!(requests.try_iter().count(), 1);
        crate::ui::click_control(cx, &name);
        assert_eq!(requests.try_iter().count(), 1);
        panel.update(cx, |p, cx| {
            p.cpu_only = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(control(cx, &name).disabled(), Some(true));
        crate::ui::click_control(cx, &name);
        assert!(requests.try_recv().is_err());
        assert!(panel.read_with(cx, |p, _| p.profile_reload_task.is_none()
            && p.selected_model_idx == 0));
    }

    #[gpui::test]
    fn changing_assistant_mode_refreshes_the_direct_chat_notice_but_not_errors(
        cx: &mut TestAppContext,
    ) {
        cx.update(UiTheme::init);
        let dir = tempfile::tempdir().unwrap();
        let rt = Arc::new(tokio::runtime::Runtime::new().unwrap());
        let panel = cx.new(|cx| ChatPanel::new("system".into(), dir.path(), rt, false, cx));
        panel.update(cx, |panel, _| {
            let mut model = picker_test_model("Direct");
            model.tool_capable = false;
            panel.available_models = vec![model];
            panel.apply_selected_chat_profile();
            for (mode, expected) in [(AssistantMode::Code, "Code mode"), (AssistantMode::Tool, "using direct chat"), (AssistantMode::Hybrid, "using direct chat")] {
                panel.set_assistant_mode(mode);
                assert!(matches!(&panel.composer_notice, Some(ComposerNotice::Profile(message)) if message.contains(expected)));
            }
            panel.cpu_only = true;
            panel.set_assistant_mode(AssistantMode::Code);
            assert!(matches!(&panel.composer_notice, Some(ComposerNotice::Profile(message)) if message.contains("Code mode")));
            panel.set_assistant_mode(AssistantMode::Hybrid);
            assert!(matches!(&panel.composer_notice, Some(ComposerNotice::Profile(message)) if message.contains("Verified CPU")));
            panel.set_connect_failed("Disconnected");
            panel.set_assistant_mode(AssistantMode::Code);
            assert!(matches!(&panel.composer_notice, Some(ComposerNotice::Error(message)) if message == "Disconnected"));
        });
    }

    #[gpui::test]
    fn queued_send_keeps_assistant_mode_until_dispatch(cx: &mut TestAppContext) {
        cx.update(UiTheme::init);
        let dir = tempfile::tempdir().unwrap();
        let rt = Arc::new(tokio::runtime::Runtime::new().unwrap());
        let panel = cx.new(|cx| ChatPanel::new("system".into(), dir.path(), rt, false, cx));
        panel.update(cx, |panel, cx| {
            for (mode, next) in [
                (AssistantMode::Code, AssistantMode::Hybrid),
                (AssistantMode::Tool, AssistantMode::Code),
                (AssistantMode::Hybrid, AssistantMode::Code),
            ] {
                panel.begin_capability_initialization();
                panel.assistant_mode = mode;
                panel.send_with_text("Find Siv".into(), cx);
                assert_eq!(panel.queued_send.as_ref().unwrap().assistant_mode, mode);
                panel.set_assistant_mode(next);
                panel.finish_capability_initialization(cx);
                let reply = panel.messages.last().unwrap().read(cx);
                assert_eq!(
                    reply.text().contains("Code mode"),
                    mode == AssistantMode::Code
                );
            }
        });
    }

    #[gpui::test]
    fn code_mode_never_starts_direct_chat(cx: &mut TestAppContext) {
        cx.update(UiTheme::init);
        let dir = tempfile::tempdir().unwrap();
        let rt = Arc::new(tokio::runtime::Runtime::new().unwrap());
        let panel = cx.new(|cx| ChatPanel::new("system".into(), dir.path(), rt, false, cx));
        panel.update(cx, |panel, cx| {
            panel.assistant_mode = AssistantMode::Code;
            for cpu_only in [false, true] {
                panel.cpu_only = cpu_only;
                panel.send_with_text("Find Siv".into(), cx);
                assert!(!panel.has_active_run());
                assert!(
                    panel
                        .messages
                        .last()
                        .unwrap()
                        .read(cx)
                        .text()
                        .contains("Code mode")
                );
            }
        });
    }

    #[gpui::test]
    fn unbound_retry_preserves_saved_turns_before_and_during_activation(cx: &mut TestAppContext) {
        use crate::chat_history::{StoredChatMessage, StoredRole};
        cx.update(UiTheme::init);
        let dir = tempfile::tempdir().unwrap();
        let rt = Arc::new(tokio::runtime::Runtime::new().unwrap());
        let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
        let store = ChatHistoryStore::open(dir.path()).unwrap();
        let id = store.create_session("Legacy", None).unwrap();
        let row = |role, text: &str, mutation_run| StoredChatMessage {
            chat: None,
            role,
            citations: None,
            text: text.into(),
            mutation_run,
            tool_call: None,
        };
        let saved = vec![
            row(StoredRole::User, "Earlier", None),
            row(StoredRole::Assistant, "Original answer", None),
            row(
                StoredRole::User,
                "Later",
                Some(graph.begin_mutation_run(None, true).unwrap()),
            ),
            row(StoredRole::Assistant, "Later answer", None),
        ];
        store.save_session(&id, "Legacy", &saved).unwrap();
        drop(store);
        for delayed in [false, true] {
            let panel =
                cx.new(|cx| ChatPanel::new("system".into(), dir.path(), rt.clone(), false, cx));
            panel.update(cx, |panel, cx| {
                panel.set_agent(
                    GraphAgent::new(
                        "http://127.0.0.1:1/v1",
                        graph.clone(),
                        Arc::new(u_forge_core::queue::InferenceQueueBuilder::new().build()),
                        None,
                        "system",
                    )
                    .unwrap(),
                );
                if delayed {
                    panel.begin_capability_initialization();
                } else {
                    panel.available_models = vec![picker_test_model("Rig")];
                }
                assert!(panel.can_retry());
                if !delayed {
                    panel.assistant_mode = AssistantMode::Code;
                    panel.available_models[0].tool_capable = false;
                    assert!(!panel.can_retry());
                    panel.retry_message(panel.messages[0].entity_id(), cx);
                    assert_eq!(panel.messages.len(), saved.len());
                    panel.available_models[0].tool_capable = true;
                    assert!(panel.can_retry());
                }
                panel.retry_message(panel.messages[usize::from(delayed)].entity_id(), cx);
                if delayed {
                    panel.available_models = vec![picker_test_model("Rig")];
                    panel.finish_capability_initialization(cx);
                }
                assert!(panel.queued_send.is_none());
                assert!(!panel.has_active_run());
                assert_eq!(panel.messages.len(), saved.len());
            });
            drop(panel);
            assert_eq!(
                ChatHistoryStore::open(dir.path())
                    .unwrap()
                    .load_messages(&id)
                    .unwrap(),
                saved
            );
        }
    }

    #[gpui::test]
    fn retry_restores_pre_admission_selection_not_current_picker(cx: &mut TestAppContext) {
        cx.update(UiTheme::init);
        let dir = tempfile::tempdir().unwrap();
        let rt = Arc::new(tokio::runtime::Runtime::new().unwrap());
        let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
        let add = |name: &str| {
            graph
                .add_object(u_forge_core::ObjectMetadata::new("npc".into(), name.into()))
                .unwrap()
        };
        let first = add("Echo");
        let second = add("Echo");
        let snapshot = u_forge_graph_view::build_snapshot(&graph).unwrap();
        let selection =
            cx.new(|_| SelectionModel::new(Arc::new(parking_lot::RwLock::new(snapshot))));
        selection.update(cx, |s, cx| s.select_by_id(Some(first), cx));
        let open = |cx: &mut Context<ChatPanel>| {
            let mut panel = ChatPanel::for_workspace(
                "system".into(),
                dir.path(),
                rt.clone(),
                false,
                Some((graph.clone(), selection.clone())),
                cx,
            );
            panel.set_agent(
                GraphAgent::new(
                    "http://127.0.0.1:1/v1",
                    graph.clone(),
                    Arc::new(u_forge_core::queue::InferenceQueueBuilder::new().build()),
                    None,
                    "system",
                )
                .unwrap(),
            );
            panel.begin_capability_initialization();
            panel
        };
        let panel = cx.new(open);
        let binding = panel.update(cx, |panel, cx| {
            panel.send_with_text("Edit this NPC".into(), cx);
            let binding = panel.queued_send.as_ref().unwrap().binding.clone().unwrap();
            assert_eq!(binding.selection(), Some(first));
            let store = ChatHistoryStore::open(dir.path()).unwrap();
            let saved = store
                .load_messages(panel.current_session_id.as_ref().unwrap())
                .unwrap();
            assert_eq!(saved[0].mutation_run.as_ref(), Some(&binding));
            panel.stop_stream(cx);
            binding
        });
        drop(panel);
        selection.update(cx, |s, cx| s.select_by_id(Some(second), cx));
        let reopened = cx.new(open);
        reopened.update(cx, |panel, cx| {
            panel.set_assistant_mode(AssistantMode::Tool);
            panel.retry_message(panel.messages[0].entity_id(), cx);
            let retry = panel.queued_send.as_ref().unwrap();
            assert_eq!(retry.assistant_mode, AssistantMode::Tool);
            assert_eq!(retry.binding.as_ref(), Some(&binding));
            panel.stop_stream(cx);
            panel.send_with_text("Edit this NPC".into(), cx);
            let fresh = panel
                .queued_send
                .as_ref()
                .unwrap()
                .binding
                .as_ref()
                .unwrap();
            assert_eq!(fresh.selection(), Some(second));
            assert_ne!(fresh, &binding);
            panel.stop_stream(cx);
        });
    }

    #[gpui::test]
    fn replacing_picker_work_and_rediscovery_supersede_queued_activation(cx: &mut TestAppContext) {
        cx.update(UiTheme::init);
        let dir = tempfile::tempdir().unwrap();
        let rt = Arc::new(tokio::runtime::Runtime::new().unwrap());
        let panel = cx.new(|cx| ChatPanel::new("system".into(), dir.path(), rt, false, cx));
        panel.update(cx, |panel, cx| {
            panel.runtime = Some(Arc::new(LemonadeRuntime::new("http://127.0.0.1:1/v1")));
            panel.available_models = vec![picker_test_model("one"), picker_test_model("two")];
            panel.reload_selected_profile(cx);
            let first = panel
                .profile_reload_task
                .as_ref()
                .unwrap()
                .cancellation
                .clone();
            panel.selected_model_idx = 1;
            panel.reload_selected_profile(cx);
            assert!(matches!(
                first.check_cancelled(),
                Err(u_forge_core::queue::InferenceError::Superseded)
            ));
            let second = panel
                .profile_reload_task
                .as_ref()
                .unwrap()
                .cancellation
                .clone();
            panel.begin_rediscovery();
            assert!(matches!(
                second.check_cancelled(),
                Err(u_forge_core::queue::InferenceError::Superseded)
            ));
        });
        cx.run_until_parked();
        panel.update(cx, |panel, _| {
            assert!(panel.profile_reload_task.is_none());
            assert!(matches!(
                panel.profile_reload_state,
                ProfileReloadState::Ready
            ));
        });
    }

    #[gpui::test]
    fn explicit_profile_reload_reports_missing_runtime(cx: &mut TestAppContext) {
        cx.update(UiTheme::init);
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().to_path_buf();
        let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
        let (panel, cx) = cx.add_window_view(move |_window, cx| {
            let mut panel = ChatPanel::new("Test assistant".into(), &db_path, runtime, false, cx);
            panel.available_models = vec![
                picker_test_model("publisher/old-GGUF"),
                picker_test_model("publisher/replacement-GGUF"),
            ];
            panel.chat_provider = Some(LemonadeChatProvider::new(
                "http://127.0.0.1:1/v1",
                "old-GGUF",
            ));
            panel
        });
        cx.update(|window, _app| window.refresh());
        cx.run_until_parked();

        panel.update(cx, |panel, cx| {
            panel.selected_model_idx = 1;
            panel.apply_selected_chat_profile();
            panel.reload_selected_profile(cx);
        });

        cx.update(|_window, app| {
            let panel = panel.read(app);
            assert_eq!(panel.selected_model_idx, 1);

            assert!(matches!(
                panel.profile_reload_state,
                ProfileReloadState::Failed(ref error)
                    if error.contains("runtime is not available")
            ));
        });
    }

    #[gpui::test]
    fn composer_toggle_keys_and_send_button_queue_one_turn(cx: &mut TestAppContext) {
        cx.update(UiTheme::init);
        let dir = tempfile::tempdir().unwrap();
        let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
        use gpui::EntityInputHandler as _;
        let panel = cx.new(|cx| {
            let mut panel = ChatPanel::new("Test".into(), dir.path(), runtime, false, cx);
            panel.managed_demand = true;
            panel
        });
        let (_, cx) =
            cx.add_window_view(|window, cx| gpui::base::Root::new(panel.clone(), window, cx));
        let field = panel.read_with(cx, |p, _| p.input_field.clone());
        let mut submits = cx.events::<TextSubmit, _>(&field);
        let area = field.update_in(cx, |f, window, cx| {
            f.focus_handle(cx).focus(window, cx);
            f.area()
        });
        area.update_in(cx, |s, window, cx| {
            s.replace_and_mark_text_in_range(None, "に", Some(1..1), window, cx);
        });
        cx.simulate_keystrokes("enter");
        let position = cx.debug_bounds("send-btn").unwrap().center();
        cx.simulate_click(position, Modifiers::default());
        assert!(submits.try_recv().is_err());
        assert!(panel.read_with(cx, |p, _| p.messages.is_empty() && p.queued_send.is_none()));
        area.update_in(cx, |s, window, cx| {
            s.replace_text_in_range(None, "", window, cx)
        });
        for (turn, key) in [
            Some("enter"),
            Some(if cfg!(target_os = "macos") {
                "cmd-enter"
            } else {
                "ctrl-enter"
            }),
            None,
            None,
        ]
        .into_iter()
        .enumerate()
        {
            if turn == 1 {
                let position = cx.debug_bounds("enter-toggle").unwrap().center();
                cx.simulate_click(position, Modifiers::default());
                assert!(!panel.read_with(cx, |p, _| p.enter_to_submit));
            }
            field.update_in(cx, |f, window, cx| {
                f.set_content("draft", cx);
                f.focus_handle(cx).focus(window, cx);
            });
            cx.run_until_parked();
            assert!(submits.try_recv().is_err());
            cx.simulate_input("a");
            cx.simulate_keystrokes(if turn == 0 { "shift-enter" } else { "enter" });
            assert_eq!(field.read_with(cx, |f, cx| f.value(cx)), "a\ndraft");
            assert!(submits.try_recv().is_err());
            if let Some(key) = key {
                cx.simulate_keystrokes(key);
                assert!(submits.try_recv().is_ok());
            } else if turn == 2 {
                crate::ui::click_control(cx, "Send");
            } else {
                cx.simulate_keystrokes("tab");
                assert!(cx.update(|window, _| {
                    gpui::base::test_support::snapshots(window)
                        .iter()
                        .any(|el| el.label() == Some("Send") && el.focused() == Some(true))
                }));
                cx.simulate_keystrokes("space");
                assert!(panel.read_with(cx, |p, _| p.queued_send.is_none()));
                cx.simulate_event(gpui::KeyUpEvent {
                    keystroke: gpui::Keystroke::parse("space").unwrap(),
                });
                cx.run_until_parked();
            }
            assert!(submits.try_recv().is_err());
            panel.update(cx, |p, cx| {
                assert!(p.queued_send.is_some());
                assert_eq!(
                    p.messages
                        .iter()
                        .filter(|m| m.read(cx).role == ChatMessageRole::User)
                        .count(),
                    turn + 1
                );
                assert_eq!(
                    p.messages
                        .iter()
                        .rev()
                        .find(|m| m.read(cx).role == ChatMessageRole::User)
                        .unwrap()
                        .read(cx)
                        .text(),
                    "a\ndraft"
                );
                assert!(field.read(cx).value(cx).is_empty());
                p.stop_stream(cx);
            });
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn send_renders_immediately_while_capabilities_finish_loading(cx: &mut TestAppContext) {
        cx.update(UiTheme::init);
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().to_path_buf();
        let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
        let (panel, cx) = cx.add_window_view(move |_window, cx| {
            let mut panel = ChatPanel::new("Test assistant".into(), &db_path, runtime, false, cx);
            panel.begin_capability_initialization();
            panel
        });

        cx.update(|_window, app| {
            panel.update(app, |panel, cx| {
                panel.send_with_text("hello".into(), cx);
                assert!(panel.streaming);
                assert!(panel.queued_send.is_some());
                assert_eq!(panel.messages.len(), 2);
                assert_eq!(panel.messages[0].read(cx).role, ChatMessageRole::User);
                assert_eq!(panel.messages[1].read(cx).role, ChatMessageRole::Assistant);
                panel.stop_stream(cx);
            });
        });
    }

    #[gpui::test]
    fn terminal_agent_text_replaces_pending_row_when_no_deltas_arrive(cx: &mut TestAppContext) {
        cx.update(UiTheme::init);
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().to_path_buf();
        let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
        let (panel, cx) = cx.add_window_view(move |_window, cx| {
            ChatPanel::new("Test assistant".into(), &db_path, runtime, false, cx)
        });

        cx.update(|_window, app| {
            panel.update(app, |panel, cx| {
                panel.streaming = true;
                panel.start_pending_assistant(cx);
                panel.apply_run_event(
                    ChatRunEvent::Terminal(ChatRunTerminal::Success {
                        full_text: Some("CUDA answer".into()),
                    }),
                    cx,
                );

                assert!(!panel.streaming);
                assert_eq!(panel.messages.len(), 1);
                assert_eq!(panel.messages[0].read(cx).text(), "CUDA answer");
                assert_eq!(
                    panel.messages[0].read(cx).answer_source(),
                    Some("CUDA answer")
                );
            });
        });
    }

    #[gpui::test]
    fn terminal_agent_text_does_not_duplicate_streamed_deltas(cx: &mut TestAppContext) {
        cx.update(UiTheme::init);
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().to_path_buf();
        let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
        let (panel, cx) = cx.add_window_view(move |_window, cx| {
            ChatPanel::new("Test assistant".into(), &db_path, runtime, false, cx)
        });

        cx.update(|_window, app| {
            panel.update(app, |panel, cx| {
                panel.streaming = true;
                let message = panel.push_text_message(
                    ChatMessageRole::Assistant,
                    "streamed answer".into(),
                    cx,
                );
                panel.streaming_assistant = Some(message);
                panel.apply_run_event(
                    ChatRunEvent::Terminal(ChatRunTerminal::Success {
                        full_text: Some("streamed answer".into()),
                    }),
                    cx,
                );

                assert_eq!(panel.messages.len(), 1);
                assert_eq!(panel.messages[0].read(cx).text(), "streamed answer");
            });
        });
    }

    #[gpui::test]
    fn release_cancels_joins_and_persists_pending_response(cx: &mut TestAppContext) {
        cx.update(UiTheme::init);
        let dir = tempfile::tempdir().unwrap();
        let rt = Arc::new(tokio::runtime::Runtime::new().unwrap());
        let panel = cx.new(|cx| ChatPanel::new("system".into(), dir.path(), rt.clone(), false, cx));
        let (old, active) = panel.update(cx, |panel, cx| {
            panel.begin_capability_initialization();
            // The session-title byte boundary splits the final character.
            panel.send_with_text(format!("{}é", "a".repeat(59)), cx);
            let _entered = rt.enter();
            let observe_pending = |panel: &mut ChatPanel, cx: &mut Context<ChatPanel>| {
                let run = ChatRunContext {
                    cancellation: panel.stream_cancellation.clone().unwrap(),
                    profile: None,
                }
                .start(|_| std::future::pending());
                let completion = run.completion.clone();
                panel.observe_run(run, None, cx);
                completion
            };
            let old = observe_pending(panel, cx);
            panel.send_with_text("replacement".into(), cx);
            let active = observe_pending(panel, cx);
            panel.stop_stream(cx);
            assert!(panel.streaming, "Stop must leave the join observed");
            (old, active)
        });
        drop(panel);
        cx.update(|_| ());
        assert!(matches!(
            old.peek(),
            Some(Err(u_forge_core::lemonade::ChatRunError::Interrupted(
                u_forge_core::queue::InferenceError::Superseded
            )))
        ));
        assert!(matches!(
            active.peek(),
            Some(Err(u_forge_core::lemonade::ChatRunError::Interrupted(
                u_forge_core::queue::InferenceError::Cancelled
            )))
        ));
        let store = ChatHistoryStore::open(dir.path()).unwrap();
        let sessions = store.list_sessions().unwrap();
        assert_eq!(sessions.len(), 1);
        let messages = store.load_messages(&sessions[0].id).unwrap();
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[1].text, "[Superseded]");
        assert_eq!(messages[2].text, "replacement");
        assert_eq!(messages[3].text, "[Cancelled]");
    }

    #[gpui::test]
    fn normalized_run_events_preserve_tool_order_and_finalize_once(cx: &mut TestAppContext) {
        cx.update(UiTheme::init);
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().to_path_buf();
        let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
        let (panel, cx) = cx.add_window_view(move |_window, cx| {
            ChatPanel::new("Test assistant".into(), &db_path, runtime, false, cx)
        });

        let db = rusqlite::Connection::open(temp_dir.path().join("chat_history.db")).unwrap();
        db.execute_batch("CREATE TABLE saves (n INTEGER); CREATE TRIGGER count_saves AFTER UPDATE ON chat_sessions BEGIN INSERT INTO saves VALUES (1); END;").unwrap();
        cx.update(|_window, app| {
            panel.update(app, |panel, cx| {
                panel.run_reducer.begin();
                panel.streaming = true;
                panel.start_pending_assistant(cx);
                panel.apply_run_event(ChatRunEvent::TextDelta("before".into()), cx);
                panel.apply_run_event(
                    ChatRunEvent::ToolCallStart {
                        internal_id: "call-1".into(),
                        name: "search_graph".into(),
                        args_display: "{}".into(),
                    },
                    cx,
                );
                panel.apply_run_event(
                    ChatRunEvent::ToolResult {
                        internal_id: "call-1".into(),
                        content: "found".into(),
                    },
                    cx,
                );
                panel.apply_generation_event(
                    panel.run_reducer.generation - 1,
                    ChatRunEvent::Terminal(ChatRunTerminal::Cancelled),
                    cx,
                );
                panel.apply_generation_event(
                    panel.run_reducer.generation - 1,
                    ChatRunEvent::TextDelta("late".into()),
                    cx,
                );
                panel.apply_run_event(ChatRunEvent::ReasoningDelta("reason".into()), cx);
                panel.apply_run_event(ChatRunEvent::TextDelta("after".into()), cx);
                panel.apply_run_event(ChatRunEvent::ReasoningDelta("more reasoning".into()), cx);
                panel.apply_run_event(ChatRunEvent::TextDelta("tail".into()), cx);
                panel.apply_run_event(
                    ChatRunEvent::ToolCallStart {
                        internal_id: "call-2".into(),
                        name: "search_graph".into(),
                        args_display: "{}".into(),
                    },
                    cx,
                );
                panel.apply_run_event(
                    ChatRunEvent::ToolResult {
                        internal_id: "call-2".into(),
                        content: "found again".into(),
                    },
                    cx,
                );
                panel.apply_run_event(
                    ChatRunEvent::Terminal(ChatRunTerminal::Success {
                        full_text: Some("final answer".into()),
                    }),
                    cx,
                );

                assert!(!panel.streaming);
                assert_eq!(panel.messages.len(), 8);
                assert_eq!(panel.messages[0].read(cx).role, ChatMessageRole::Assistant);
                assert_eq!(panel.messages[0].read(cx).text(), "before");
                assert_eq!(panel.messages[1].read(cx).role, ChatMessageRole::ToolCall);
                assert_eq!(panel.messages[2].read(cx).text(), "reason");
                assert_eq!(panel.messages[3].read(cx).text(), "after");
                assert_eq!(panel.messages[4].read(cx).text(), "more reasoning");
                assert_eq!(panel.messages[5].read(cx).text(), "tail");
                for (i, msg) in panel.messages.iter().enumerate() {
                    let row = msg.read(cx);
                    assert_eq!(
                        row.answer_source(),
                        matches!(i, 0 | 3 | 5 | 7).then_some(row.text())
                    );
                }
                let session_id = panel.current_session_id.clone();
                let session_count = panel.session_list.len();

                panel.apply_run_event(
                    ChatRunEvent::Terminal(ChatRunTerminal::ProviderFailure("late".into())),
                    cx,
                );
                assert_eq!(panel.current_session_id, session_id);
                assert_eq!(panel.session_list.len(), session_count);
                assert_eq!(panel.messages.len(), 8);
            });
        });
        let saves: i64 = db
            .query_row("SELECT count(*) FROM saves", [], |row| row.get(0))
            .unwrap();
        assert_eq!(saves, 1);
        let store = ChatHistoryStore::open(temp_dir.path()).unwrap();
        let rows = store
            .load_messages(&store.list_sessions().unwrap()[0].id)
            .unwrap();
        assert_eq!(rows.len(), 8);
        assert_eq!(
            rows[6].tool_call.as_ref().unwrap().result.as_deref(),
            Some("found again")
        );
        assert_eq!(rows[7].text, "final answer");
    }

    #[test]
    fn available_model_maps_one_profile_to_rig_parameters() {
        let model = AvailableModel {
            base_name: None,
            model_id: "model".into(),
            checkpoint: "checkpoint".into(),
            recipe: "llamacpp".into(),
            backend: Some("vulkan".into()),
            load_options: ModelLoadOptions::default(),
            tool_capable: true,
            reasoning_capable: true,
            logical: None,
            generation: ChatDeviceConfig {
                max_tokens: Some(999),
                ..Default::default()
            },
            effective_limits: Some(EffectiveChatLimits {
                load_context: Some(4096),
                context: 4096,
                direct_generation: 400,
                agent_generation: 300,
                diagnostics: Vec::new(),
            }),
            max_tool_turns: 7,
            agent_budget: u_forge_core::AgentBudgetConfig::default()
                .reconcile(4096)
                .unwrap(),
        };
        let params = model.agent_params(
            AssistantMode::Tool,
            SamplingOverrides {
                temperature: Some(0.25),
                top_p: Some(0.8),
                repetition_penalty: Some(1.1),
                ..Default::default()
            },
        );
        assert_eq!(params.assistant_mode, AssistantMode::Tool);
        assert_eq!(params.max_tokens, Some(300));
        assert_eq!(params.temperature, Some(0.25));
        assert!((params.top_p.unwrap() - 0.8).abs() < 1e-6);
        assert!((params.repetition_penalty.unwrap() - 1.1).abs() < 1e-6);
        assert_eq!(params.max_tool_turns, 7);
        assert_eq!(params.budget.context_tokens, 4096);
        assert_eq!(model.device_slot(), Some("gpu"));
    }

    #[test]
    fn assistant_controls_only_lock_during_an_active_response() {
        assert!(!assistant_controls_locked(
            false,
            false,
            &ProfileReloadState::Ready
        ));
        assert!(assistant_controls_locked(
            true,
            false,
            &ProfileReloadState::Ready
        ));
        assert!(!assistant_controls_locked(
            false,
            true,
            &ProfileReloadState::Ready
        ));
        assert!(!assistant_controls_locked(
            false,
            false,
            &ProfileReloadState::Reloading
        ));
        assert!(!assistant_controls_locked(
            false,
            false,
            &ProfileReloadState::Failed("load failed".into())
        ));
    }

    #[test]
    fn model_picker_removes_registry_packaging_noise() {
        assert_eq!(
            picker_test_model("publisher/Gemma-4-26B-A4B-it-GGUF").picker_label(),
            "Gemma 4 26B A4B it (GPU)"
        );
    }
}
