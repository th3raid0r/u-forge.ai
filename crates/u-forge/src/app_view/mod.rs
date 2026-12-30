mod cpu_routing;
mod desktop;
pub(crate) use cpu_routing::LIMITATIONS as CPU_ROUTING_LIMITATIONS;
pub use desktop::Desktop;
use desktop::Launch;
mod lemonade;
pub(crate) use lemonade::enable_hq_device;
mod onboarding;
mod render;
mod schemas;
mod snapshot;
mod state;

#[cfg(test)]
mod graph_refresh_tests;

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, Context, Empty, Entity, FocusHandle, Focusable, Pixels, Point, Subscription, Window,
    point, prelude::*, px,
};
use parking_lot::RwLock;
use tracing::Instrument;
use u_forge_agent::GraphAgent;
use u_forge_core::{
    AppConfig, EmbeddingOutcome, EmbeddingPlan, EmbeddingProgress, GraphChange, KnowledgeGraph,
    ObjectMetadata, SchemaManager,
    ingest::build_hq_embed_queue_with_connection,
    lemonade::{
        Capability, EmbeddedLemonade, LemonadeChatProvider, LemonadeConnection, LemonadeManagement,
        LemonadeOwnership, LemonadeRuntime, LemonadeServerCatalog, ManagementEventKind,
        ManagementProgressEvent, ModelSelector, ProviderFactory, SetupRole, chat_component_state,
        chat_selection::ChatProfiles, component_state, initial_setup_components,
        resolve_runtime_connection, select_setup_backend,
    },
    queue::{CancellationToken, InferenceQueueBuilder},
    types::ObjectId,
};
use u_forge_graph_view::GraphSnapshot;

use lemonade::LemonadeInitState;
use state::AppState;

use crate::actions::{ActionContext, native_menus};
use crate::chat_panel::{
    AvailableModel, ChatPanel, ConnectRequested, ToggleAssistantZoomRequested,
};
use crate::confirmation_modal::{
    ConfirmationAccepted, ConfirmationAlternative, ConfirmationCancelled, ConfirmationModal,
};
use crate::dock_state::{DockFocusIntent, DockState};
use crate::graph_canvas::GraphCanvas;
use crate::node_editor::{CloseDirtyTabRequested, EditorSaveResult, NodeEditorPanel};
use crate::node_panel::{CreateNodeRequest, DeleteNodeRequest, NodePanel};
use crate::panel_contracts::{PanelId, WorldCanvasViewId};
use crate::path_picker::{
    PathCancelled, PathConfirmed, PathPickerKind, PathPickerModal, PickerMode,
};
use crate::search_panel::SearchPanel;
use crate::selection_model::SelectionModel;
use crate::settings_view::{
    RefreshChatProfiles, SettingsRebuildRequested, SettingsSaveRequested, SettingsView,
};
use crate::setup_panel::{
    SetupBackendInstallRequested, SetupClosed, SetupDownloadOperation, SetupDownloadRequested,
    SetupPanel, SetupRecheck, SetupRequested,
};
use crate::startup::{LEMONADE_METADATA_READY_MESSAGE, StartupMilestone, StartupTimeline};
use crate::ui::theme::UiTheme;
use crate::window_chrome::WindowControlFocusHandles;
use crate::world_setup::{
    StartWorld, WorldCreateRequested, WorldHandoffRequested, WorldSetupClosed, WorldSetupModal,
};

// Setup checks the selected rules; a handoff supplies its own.
enum WorldCreation {
    Setup(u_forge_core::SchemaPreview, Option<std::path::PathBuf>),
    Handoff(std::path::PathBuf),
}

/// Existing-node upserts commute by ID: the snapshot fetches the latest row
/// once per ID. Any structural event or gap invalidates the entire delta.
struct GraphChangeBatch {
    metadata_ids: Option<HashSet<ObjectId>>,
    lagged_messages: u64,
}

impl GraphChangeBatch {
    fn new() -> Self {
        Self {
            metadata_ids: Some(HashSet::new()),
            lagged_messages: 0,
        }
    }

    fn push(&mut self, change: GraphChange) {
        match change {
            GraphChange::ObjectUpserted { id, created: false } => {
                if let Some(ids) = &mut self.metadata_ids {
                    ids.insert(id);
                }
            }
            _ => self.metadata_ids = None,
        }
    }

    fn lagged(&mut self, skipped: u64) {
        self.metadata_ids = None;
        self.lagged_messages = self.lagged_messages.saturating_add(skipped);
    }
}

// ── Root app view ─────────────────────────────────────────────────────────────

// ── Drag marker types ─────────────────────────────────────────────────────────

/// Drag marker for resizing the left sidebar edge.
pub(crate) struct ResizeSidebar;
impl Render for ResizeSidebar {
    fn render(&mut self, _: &mut gpui::Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// Drag marker for resizing the editor/canvas vertical split.
pub(crate) struct ResizeEditorCanvas;
impl Render for ResizeEditorCanvas {
    fn render(&mut self, _: &mut gpui::Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// Drag marker for resizing the right panel edge.
pub(crate) struct ResizeRightPanel;
impl Render for ResizeRightPanel {
    fn render(&mut self, _: &mut gpui::Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// Number of frame-cost samples retained for the rolling perf-overlay average.
const FRAME_TIME_WINDOW: usize = 60;

/// Fixed-size ring buffer of recent frame costs in microseconds. Recording
/// is gated on `AppView::perf_enabled`; `clear()` resets the write cursor
/// when the overlay is toggled off so stale samples don't bleed across
/// enable/disable cycles.
#[derive(Debug, Clone)]
pub(crate) struct FrameTimeRing {
    samples: [u64; FRAME_TIME_WINDOW],
    /// Count of valid samples (0..=FRAME_TIME_WINDOW).
    len: usize,
    /// Index of the next write slot (wraps modulo FRAME_TIME_WINDOW).
    write: usize,
}

impl Default for FrameTimeRing {
    fn default() -> Self {
        Self {
            samples: [0; FRAME_TIME_WINDOW],
            len: 0,
            write: 0,
        }
    }
}

impl FrameTimeRing {
    pub(crate) fn push(&mut self, sample: u64) {
        self.samples[self.write] = sample;
        self.write = (self.write + 1) % FRAME_TIME_WINDOW;
        if self.len < FRAME_TIME_WINDOW {
            self.len += 1;
        }
    }

    pub(crate) fn clear(&mut self) {
        self.len = 0;
        self.write = 0;
    }

    /// Mean of the recorded samples, or `None` when the buffer is empty.
    pub(crate) fn average(&self) -> Option<u64> {
        if self.len == 0 {
            return None;
        }
        let sum: u64 = self.samples[..self.len].iter().sum();
        Some(sum / self.len as u64)
    }
}

pub struct AppView {
    // ── Non-render state (graph, queues, config, status strings) ─────────────
    pub(crate) state: AppState,
    // ── GPUI entity handles ───────────────────────────────────────────────────
    pub(crate) graph_canvas: Entity<GraphCanvas>,
    pub(crate) node_panel: Entity<NodePanel>,
    pub(crate) search_panel: Entity<SearchPanel>,
    pub(crate) document_search: Option<Entity<crate::pdf_library::Search>>,
    pub(crate) node_editor: Entity<NodeEditorPanel>,
    pub(crate) chat_panel: Entity<ChatPanel>,
    pub(crate) setup_panel: Entity<SetupPanel>,
    /// Single-flight lifecycle for Lemonade discovery and capability loading.
    lemonade_init_state: LemonadeInitState,
    /// Rejects late UI writes from superseded discovery attempts.
    lemonade_init_generation: u64,
    lemonade_init_started: std::time::Instant,
    /// Locked-write baseline, including fields deliberately not applied live.
    saved_config: Option<AppConfig>,
    setup_installing: bool,
    // A superseding Save can restore the old limit during an in-flight /set.
    profile_limit_pending: bool,
    profile_revision: u64,
    demand_token: CancellationToken,
    acquisition_issues: Vec<String>,
    active_routes: Option<lemonade::Routes>,
    pending_sweep: Option<bool>,
    profile_pending: bool,
    // Assistant switches may rediscover, but never provision after drain.
    profile_discovery_only: bool,
    // Snapshot at durable Save, before an in-flight turn can delay management.
    profile_review: Option<Arc<lemonade::AcquisitionReview>>,
    cpu_launch: Option<cpu_routing::CpuLaunch>,
    cpu_chat: Option<Arc<u_forge_core::lemonade::cpu_chat::CpuChat>>,
    cpu_status: String,
    cpu_external: bool,
    /// Process-wide launch clock shared with startup work and paint callbacks.
    pub(crate) startup: StartupTimeline,
    pub(crate) selection: Entity<SelectionModel>,
    // ── UI layout state ───────────────────────────────────────────────────────
    menu: Option<crate::ui::popup::Popup>,
    // Route native toolbar actions even before the first workspace focus.
    workspace_actions: FocusHandle,
    pub(crate) file_menu_button_focus: FocusHandle,
    pub(crate) view_menu_button_focus: FocusHandle,
    /// Bottom-left window coordinates measured from the File/View buttons.
    pub(crate) menu_anchors: Rc<Cell<[Point<Pixels>; 2]>>,
    pub(crate) window_control_focus: WindowControlFocusHandles,
    backend_tab: bool,
    application_tab: bool,
    first_run: bool,
    reopened: bool,
    bootstrap: onboarding::Bootstrap,
    pub(crate) world_setup: Option<Entity<WorldSetupModal>>,
    _world_setup_subs: Vec<Subscription>,
    pub(crate) active_world_canvas_view: WorldCanvasViewId,
    canvas_tab_scroll: gpui::ScrollHandle,
    pub(crate) settings_view: Option<Entity<SettingsView>>,
    _settings_subs: Vec<Subscription>,
    pdf_library: Option<(Entity<crate::pdf_library::LibraryView>, Subscription)>,
    pub(crate) readers: Vec<Entity<crate::pdf_library::Reader>>,
    pub(crate) ui_font_size: f32,
    pub(crate) ui_interface_size: f32,
    pub(crate) show_advanced_controls: bool,
    pub(crate) window_controls_left: bool,
    pub(crate) dock_state: DockState,
    /// Last focused descendant per workspace region, used when a dock is
    /// revisited after F6 traversal or a close/reopen cycle.
    last_region_focus: HashMap<FocusRegion, FocusHandle>,
    last_selected_panel: Option<PanelId>,
    workspace_state_path: std::path::PathBuf,
    workspace_persist_task: Option<gpui::Task<()>>,
    /// Owns the user-initiated import so replacement and shutdown are explicit.
    import_cancellation: Option<CancellationToken>,
    import_task: Option<gpui::Task<()>>,
    projection_task: Option<(CancellationToken, gpui::Task<()>)>,
    keyword_status: Option<KeywordStatus>,
    failed_editor_save: Option<EditorSaveResult>,
    import_generation: u64,
    // ── Path picker modal ─────────────────────────────────────────────────────
    /// One-step, session-only return path. Never an undo of authored data.
    previous_schemas: Option<u_forge_core::PreviousSchemas>,
    /// Active path-picker dialog and which field it's editing, or None.
    pub(crate) path_picker: Option<(PathPickerKind, Entity<PathPickerModal>)>,
    /// Subscriptions for the active path picker's confirm/cancel events.
    _path_picker_subs: Vec<Subscription>,
    // ── Destructive-action confirmation ──────────────────────────────────────
    pub(crate) confirmation: Option<Entity<ConfirmationModal>>,
    pending_destructive_action: Option<DestructiveAction>,
    _confirmation_subs: Vec<Subscription>,
    // ── GPUI bookkeeping ──────────────────────────────────────────────────────
    /// Subscriptions kept alive so handlers fire (node events, chat connect).
    _node_subs: Vec<Subscription>,
    /// Ensures owned Lemonade cleanup is awaited on an ordinary application quit.
    _app_quit_sub: Subscription,
    /// Only the foreground owns shutdown; Tokio just waits for the signal.
    lemonade_signal: Option<tokio::task::AbortHandle>,
    /// Coalesces core mutation events into incremental graph refreshes.
    _graph_change_task: Option<gpui::Task<()>>,
    snapshot_refresh: snapshot::SnapshotRefresh,
    /// Delivers Lemonade backend/model SSE progress independently of setup UI.
    _management_event_task: Option<gpui::Task<()>>,
    /// Targets with an active client-owned transfer, used by the exit guard.
    active_management_operations: HashSet<String>,
    // ── Perf overlay ──────────────────────────────────────────────────────────
    /// Whether the perf overlay is visible.
    pub(crate) perf_enabled: bool,
    /// Frame cost (µs) of the last rendered frame, measured via canvas timer
    /// (render-tree build + GPUI layout pass + paint start).
    pub(crate) last_frame_cost_us: u64,
    /// Fixed-size ring buffer of recent frame costs (µs). Written by the
    /// timing canvas only while the perf overlay is visible; summed once
    /// per frame to compute `avg_ms`. Fixed array avoids any per-frame
    /// allocation from the prior `VecDeque`.
    pub(crate) frame_times_us: FrameTimeRing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeywordStatus {
    Current,
    Indexing,
    Retry,
}

impl KeywordStatus {
    // A previous save can finish indexing after a later save failed.
    // Only the editor's result should report what was saved.
    fn notice(self) -> Option<&'static str> {
        match self {
            Self::Current => None,
            Self::Indexing => Some("Indexing keywords…"),
            Self::Retry => Some("Keyword indexing pending — retry on Save or reopen"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DestructiveAction {
    DeleteNode(ObjectId),
    ClearData,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum FocusRegion {
    Panel(PanelId),
    WorldCanvas,
}

fn next_focus_index(current: Option<usize>, len: usize, reverse: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(match (current, reverse) {
        (Some(0), true) | (None, true) => len - 1,
        (Some(index), true) => index - 1,
        (Some(index), false) => (index + 1) % len,
        (None, false) => 0,
    })
}

impl AppView {
    pub(crate) fn toggle_dock_panel(
        &mut self,
        panel: PanelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if panel == PanelId::Assistant && self.dock_state.is_panel_active(panel) {
            self.chat_panel
                .update(cx, |chat, _cx| chat.last_render_us = 0);
        }
        if panel == PanelId::DocumentSearch && !self.ensure_document_search(cx) {
            cx.notify();
            return;
        }
        let focus = self.dock_state.toggle_panel(panel);
        self.sync_dock_presentational_state(cx);
        self.apply_dock_focus_intent(focus, window, cx);
        self.schedule_workspace_persist(cx);
        cx.notify();
    }

    fn apply_dock_focus_intent(
        &mut self,
        intent: DockFocusIntent,
        window: &mut Window,
        cx: &mut App,
    ) {
        match intent {
            DockFocusIntent::Panel(panel) => {
                self.focus_region(FocusRegion::Panel(panel), window, cx)
            }
            DockFocusIntent::WorldCanvas => self.focus_region(FocusRegion::WorldCanvas, window, cx),
        }
    }

    pub(crate) fn cycle_workspace_focus(
        &mut self,
        reverse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let regions = if let Some(zoomed) = self.dock_state.zoomed_panel() {
            vec![FocusRegion::Panel(zoomed)]
        } else {
            let mut regions = Vec::with_capacity(4);
            if self
                .dock_state
                .is_open(crate::panel_contracts::DockPosition::Left)
            {
                regions.push(FocusRegion::Panel(
                    self.dock_state
                        .active_panel(crate::panel_contracts::DockPosition::Left),
                ));
            }
            regions.push(FocusRegion::WorldCanvas);
            if self
                .dock_state
                .is_open(crate::panel_contracts::DockPosition::Bottom)
            {
                regions.push(FocusRegion::Panel(PanelId::Details));
            }
            if self
                .dock_state
                .is_open(crate::panel_contracts::DockPosition::Right)
            {
                regions.push(FocusRegion::Panel(PanelId::Assistant));
            }
            regions
        };
        if regions.is_empty() {
            return;
        }
        let current = regions
            .iter()
            .position(|region| self.region_contains_focus(*region, window, cx));
        let Some(next) = next_focus_index(current, regions.len(), reverse) else {
            return;
        };
        self.focus_region(regions[next], window, cx);
    }

    fn region_contains_focus(&self, region: FocusRegion, window: &Window, cx: &App) -> bool {
        match region {
            FocusRegion::Panel(PanelId::World) => self
                .node_panel
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx),
            FocusRegion::Panel(PanelId::DocumentSearch) => self
                .document_search
                .as_ref()
                .is_some_and(|panel| panel.focus_handle(cx).contains_focused(window, cx)),
            FocusRegion::Panel(PanelId::Search) => self
                .search_panel
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx),
            FocusRegion::Panel(PanelId::Assistant) => self
                .chat_panel
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx),
            FocusRegion::Panel(PanelId::Details) => self
                .node_editor
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx),
            FocusRegion::WorldCanvas => self
                .region_focus_handle(region, cx)
                .contains_focused(window, cx),
        }
    }

    fn region_focus_handle(&self, region: FocusRegion, cx: &App) -> FocusHandle {
        match region {
            FocusRegion::Panel(PanelId::World) => self.node_panel.read(cx).focus_handle(cx),
            FocusRegion::Panel(PanelId::Search) => self.search_panel.read(cx).focus_handle(cx),
            FocusRegion::Panel(PanelId::DocumentSearch) => self
                .document_search
                .as_ref()
                .expect("mounted document search")
                .focus_handle(cx),
            FocusRegion::Panel(PanelId::Assistant) => self.chat_panel.read(cx).focus_handle(cx),
            FocusRegion::Panel(PanelId::Details) => self.node_editor.read(cx).focus_handle(cx),
            FocusRegion::WorldCanvas => match self.active_world_canvas_view {
                WorldCanvasViewId::Connections => self.graph_canvas.read(cx).focus_handle(cx),
                WorldCanvasViewId::Settings | WorldCanvasViewId::BackendSettings => self
                    .settings_view
                    .as_ref()
                    .expect("open preferences tab")
                    .read(cx)
                    .focus_handle(cx),
                WorldCanvasViewId::DocumentReader(id) => self
                    .readers
                    .iter()
                    .find(|r| r.entity_id() == id)
                    .expect("open document tab")
                    .focus_handle(cx),
                WorldCanvasViewId::DocumentLibrary => self
                    .pdf_library
                    .as_ref()
                    .expect("open library tab")
                    .0
                    .read(cx)
                    .focus_handle(cx),
            },
        }
    }

    fn remember_current_region_focus(&mut self, window: &Window, cx: &App) {
        let Some(focused) = window.focused(cx) else {
            return;
        };
        for region in [
            FocusRegion::Panel(PanelId::World),
            FocusRegion::Panel(PanelId::Search),
            FocusRegion::Panel(PanelId::DocumentSearch),
            FocusRegion::WorldCanvas,
            FocusRegion::Panel(PanelId::Details),
            FocusRegion::Panel(PanelId::Assistant),
        ] {
            if self.region_contains_focus(region, window, cx) {
                self.last_region_focus.insert(region, focused);
                if let FocusRegion::Panel(panel) = region {
                    self.last_selected_panel = Some(panel);
                }
                return;
            }
        }
    }

    fn focus_region(&mut self, region: FocusRegion, window: &mut Window, cx: &mut App) {
        self.remember_current_region_focus(window, cx);
        let root_focus = self.region_focus_handle(region, cx);
        if let Some(previous) = self.last_region_focus.get(&region)
            && root_focus.contains(previous, window)
        {
            previous.focus(window, cx);
        } else {
            root_focus.focus(window, cx);
        }
    }

    pub(crate) fn toggle_focused_panel_zoom(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = if self
            .node_panel
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx)
        {
            Some(PanelId::World)
        } else if self
            .search_panel
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx)
        {
            Some(PanelId::Search)
        } else if self.region_contains_focus(
            FocusRegion::Panel(PanelId::DocumentSearch),
            window,
            cx,
        ) {
            Some(PanelId::DocumentSearch)
        } else if self
            .chat_panel
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx)
        {
            Some(PanelId::Assistant)
        } else if self
            .node_editor
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx)
        {
            Some(PanelId::Details)
        } else {
            self.last_selected_panel
        };
        if let Some(panel) = panel {
            self.dock_state.toggle_zoom(panel);
            self.sync_dock_presentational_state(cx);
            self.schedule_workspace_persist(cx);
            cx.notify();
        }
    }

    fn chat_catalog(&self) -> Option<&LemonadeServerCatalog> {
        self.state.lemonade_catalog.as_ref().filter(|catalog| {
            self.state
                .lemonade_connection
                .as_ref()
                .is_some_and(|c| c.api_base() == catalog.base_url)
                // Discovery evidence and provider readiness are independent.
                // Never reuse the pre-reconfiguration catalog after a failure.
                && catalog.topology().snapshot_started_at() >= Some(self.lemonade_init_started)
        })
    }

    fn had_models(&self) -> bool {
        self.chat_catalog()
            .is_some_and(|catalog| !catalog.models.is_empty())
    }

    fn sync_chat_catalog(&self, cx: &mut Context<Self>) {
        if let Some(settings) = &self.settings_view {
            settings.update(cx, |view, cx| {
                view.sync_chat_catalog(self.chat_catalog(), cx)
            });
        }
    }

    /// Discovery and downloads can finish out of order. All writers use
    /// the newest observation, including for their own follow-up work.
    pub(crate) fn publish_catalog(
        &mut self,
        catalog: LemonadeServerCatalog,
        cx: &mut Context<Self>,
    ) -> LemonadeServerCatalog {
        if let Some(current) = &self.state.lemonade_catalog
            && current.base_url == catalog.base_url
            && current.topology().snapshot_started_at() >= catalog.topology().snapshot_started_at()
        {
            return current.clone();
        }
        // Compare observations as they were published. A refresh may itself
        // age out before retrieval finishes; that isn't a change of profile.
        let config = &self.state.app_config;
        self.state.catalog_chat_profile = ChatProfiles::from_catalog(&catalog, config)
            .resolve(config.chat.mode(), &config.chat)
            .profile
            .cloned();
        self.state.lemonade_catalog = Some(catalog.clone());
        self.sync_chat_catalog(cx);
        catalog
    }

    fn saved_settings(&self) -> &AppConfig {
        self.saved_config.as_ref().unwrap_or(&self.state.app_config)
    }

    pub(crate) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_preferences(self.uses_cpu_routing(), window, cx);
    }

    pub(crate) fn open_backend_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_preferences(true, window, cx);
    }

    fn open_preferences(&mut self, backend: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_current_region_focus(window, cx);
        self.select_preferences(backend, cx);
        if backend && !self.uses_cpu_routing() {
            self.refresh_downloads_on_open(cx);
        }
        let focus = self
            .settings_view
            .as_ref()
            .unwrap()
            .read(cx)
            .focus_handle(cx);
        window.defer(cx, move |window, cx| focus.focus(window, cx));
    }

    fn restore_docks(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = self.dock_state.zoomed_panel() {
            self.dock_state.toggle_zoom(panel);
            self.sync_dock_presentational_state(cx);
            self.refresh_native_menus(cx);
        }
    }

    fn canvas_tab_index(&self) -> usize {
        match self.active_world_canvas_view {
            WorldCanvasViewId::Connections => 0,
            WorldCanvasViewId::Settings => 1,
            WorldCanvasViewId::BackendSettings => 1 + usize::from(self.application_tab),
            WorldCanvasViewId::DocumentReader(id) => {
                1 + usize::from(self.application_tab)
                    + usize::from(self.backend_tab)
                    + usize::from(self.pdf_library.is_some())
                    + self
                        .readers
                        .iter()
                        .position(|r| r.entity_id() == id)
                        .expect("open document tab")
            }
            WorldCanvasViewId::DocumentLibrary => {
                1 + usize::from(self.application_tab) + usize::from(self.backend_tab)
            }
        }
    }

    fn select_preferences(&mut self, backend: bool, cx: &mut Context<Self>) {
        self.restore_docks(cx);
        if self.settings_view.is_none() {
            let settings = cx.new(|cx| {
                let mut settings = SettingsView::new(self.saved_settings().clone(), None, cx);
                if self.uses_cpu_routing() {
                    settings.set_cpu_routing(self.cpu_chat.clone(), self.cpu_status.clone(), cx);
                } else {
                    settings.bind_service(&self.setup_panel, cx);
                    settings.track_chat_session(&self.chat_panel, &self.state.app_config.chat, cx);
                    settings.show_live_profile(
                        &self.state.app_config.chat,
                        self.profile_pending,
                        cx,
                    );
                    settings.set_chat_catalog(self.chat_catalog().cloned(), cx);
                    settings.set_retrieval_status(self.state.retrieval_status.clone(), cx);
                }
                settings
            });
            let saved = cx.subscribe(
                &settings,
                |this, _settings, _: &SettingsSaveRequested, cx| {
                    this.apply_settings(false, cx);
                },
            );
            let rebuild = cx.subscribe(
                &settings,
                |this, _settings, event: &SettingsRebuildRequested, cx| {
                    this.request_rebuild_embedding_index(event.0, cx);
                },
            );
            let refresh = cx.subscribe(&settings, |this, settings, _: &RefreshChatProfiles, cx| {
                this.refresh_chat_profiles(settings, cx);
            });
            let changed = cx.observe(&settings, |_, _, cx| cx.notify());
            self.settings_view = Some(settings);
            self._settings_subs = vec![saved, rebuild, refresh, changed];
        }
        self.backend_tab |= backend;
        self.application_tab |= !backend;
        self.active_world_canvas_view = if backend {
            WorldCanvasViewId::BackendSettings
        } else {
            WorldCanvasViewId::Settings
        };
        self.canvas_tab_scroll
            .scroll_to_item(self.canvas_tab_index());
        self.settings_view
            .as_ref()
            .unwrap()
            .update(cx, |settings, cx| {
                if settings.backend != backend {
                    settings.status_for_navigation(backend, cx);
                }
                if backend {
                    settings.recheck_expired_catalog(cx);
                }
            });
        cx.notify();
    }

    pub(crate) fn show_connections(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_world_canvas_view = WorldCanvasViewId::Connections;
        self.canvas_tab_scroll.scroll_to_item(0);
        self.graph_canvas
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
        cx.notify();
    }

    fn close_settings_now(&mut self, cx: &mut Context<Self>) {
        if let Some(settings) = &self.settings_view {
            if settings.read(cx).backend {
                self.backend_tab = false;
            } else {
                self.application_tab = false;
            }
            if self.backend_tab || self.application_tab {
                settings.update(cx, |settings, cx| {
                    settings.discard(self.saved_settings(), cx)
                });
            } else {
                self.settings_view = None;
                self._settings_subs.clear();
            }
        }
        self.active_world_canvas_view = WorldCanvasViewId::Connections;
        self.canvas_tab_scroll.scroll_to_item(0);
        if !self.state.schema_loaded && !self.backend_tab {
            self.open_world_setup(cx);
        }
        cx.notify();
    }

    pub(crate) fn request_close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(settings) = self.settings_view.clone() else {
            return;
        };
        if !settings.read(cx).is_dirty() {
            self.close_settings_now(cx);
            self.graph_canvas
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
            return;
        }

        let return_focus = settings.read(cx).focus_handle(cx);
        let modal = cx.new(|_| {
            ConfirmationModal::new(
                "Save settings before closing?".to_string(),
                format!(
                    "{} has unsaved changes.",
                    self.active_world_canvas_view.title()
                ),
                "Save Settings".to_string(),
                return_focus,
            )
            .with_alternative("Discard")
            .non_destructive()
        });
        let accepted = cx.subscribe(&modal, |this, _modal, _event: &ConfirmationAccepted, cx| {
            this.confirmation = None;
            this._confirmation_subs.clear();
            this.apply_settings(true, cx);
            cx.notify();
        });
        let discarded = cx.subscribe(
            &modal,
            |this, _modal, _event: &ConfirmationAlternative, cx| {
                this.confirmation = None;
                this._confirmation_subs.clear();
                this.close_settings_now(cx);
            },
        );
        let cancelled = cx.subscribe(
            &modal,
            |this, _modal, _event: &ConfirmationCancelled, cx| {
                this.confirmation = None;
                this._confirmation_subs.clear();
                cx.notify();
            },
        );
        self.confirmation = Some(modal);
        self._confirmation_subs = vec![accepted, discarded, cancelled];
        cx.notify();
    }

    // Read-only discovery, on request. Do not run Setup, change capacity or
    // activate providers merely to refresh an expired topology observation.
    fn refresh_chat_profiles(&mut self, settings: Entity<SettingsView>, cx: &mut Context<Self>) {
        let Some(connection) = self
            .state
            .lemonade_connection
            .clone()
            .filter(|_| !self.uses_cpu_routing())
        else {
            settings.update(cx, |view, cx| {
                view.set_chat_catalog(None, cx);
                view.set_error(
                    "Connect to Lemonade before refreshing chat choices.".into(),
                    cx,
                );
            });
            return;
        };
        let generation = self.lemonade_init_generation;
        let runtime = self.state.tokio_rt.clone();
        let client = connection.clone();
        let had_models = self.had_models();
        let started = std::time::Instant::now();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(
                    async move { runtime.block_on(lemonade::read_inventory(client, had_models)) },
                )
                .await;
            this.update(cx, |app, cx| {
                let current = generation == app.lemonade_init_generation
                    && app
                        .state
                        .lemonade_connection
                        .as_ref()
                        .is_some_and(|c| Arc::ptr_eq(c, &connection));
                // Discovery belongs to the connection, even if its tab closed.
                // Only the initiating tab owns the refresh spinner and error.
                let result = if current {
                    match result {
                        Ok(catalog) => Ok(Some(app.publish_catalog(catalog, cx))),
                        // Another observer can finish while the tab owns its
                        // spinner. Don't erase its newer successful observation.
                        Err(error) => app
                            .chat_catalog()
                            .filter(|c| c.topology().snapshot_started_at() >= Some(started))
                            .cloned()
                            .map(Some)
                            .ok_or(error),
                    }
                } else {
                    Ok(app.chat_catalog().cloned())
                };
                if app.settings_view.as_ref() == Some(&settings) {
                    settings.update(cx, |view, cx| match result {
                        Ok(catalog) => view.set_chat_catalog(catalog, cx),
                        Err(_) => {
                            view.set_chat_catalog(None, cx);
                            view.set_error(
                                "Could not refresh chat choices. Check Lemonade and retry.".into(),
                                cx,
                            );
                        }
                    });
                }
            })
            .ok();
        })
        .detach();
    }

    fn apply_settings(&mut self, close_after_save: bool, cx: &mut Context<Self>) {
        if self.uses_cpu_routing() {
            return; // No competing writer or mutable profiles inside this launch.
        }
        let Some(settings) = self.settings_view.clone() else {
            return;
        };
        let backend = settings.read(cx).backend;
        if !backend
            && settings
                .read(cx)
                .limits_conflict(&self.saved_settings().chat)
        {
            settings.update(cx, |view, cx| {
                view.set_error(
                    "Assistant limits changed on disk. Reload the profile before saving.".into(),
                    cx,
                )
            });
            return;
        }
        let mut next_config = settings.read(cx).candidate(self.saved_settings(), backend);
        let review = match self.prepare_live_profile(settings.read(cx), &next_config) {
            Ok(review) => review,
            Err(error) => {
                settings.update(cx, |view, cx| {
                    view.recheck_route_draft_catalog(cx);
                    view.set_error(error.into(), cx);
                });
                return;
            }
        };
        next_config.source_path = self.state.app_config.source_path.clone();
        if next_config.lemonade.max_loaded_models == 0 {
            settings.update(cx, |settings, cx| {
                settings.set_error(
                    "Lemonade max_loaded_models must be at least 1.".to_string(),
                    cx,
                )
            });
            return;
        }
        let result = if backend {
            self.saved_settings()
                .persist_backend_profiles(&next_config.backend_profiles())
        } else {
            self.saved_settings()
                .persist_settings(&next_config)
                .map(|path| {
                    next_config.source_path = Some(path);
                    next_config
                })
        };
        let mut next_config = match result {
            Ok(saved) => saved,
            Err(error) => {
                let message = format!("Could not save settings: {error}");
                self.state.data_status = Some(message.clone());
                settings.update(cx, |settings, cx| settings.set_error(message, cx));
                cx.notify();
                return;
            }
        };
        let restart_required = next_config.storage.db_path != self.state.app_config.storage.db_path;
        let limit_changed = backend
            && next_config.lemonade.max_loaded_models
                != self.saved_settings().lemonade.max_loaded_models;
        let external_limit = limit_changed
            && self
                .state
                .lemonade_connection
                .as_ref()
                .is_some_and(|connection| connection.ownership() == LemonadeOwnership::External);
        let running = &self.state.app_config.chat;
        let assistant_mode_changed = next_config.chat.assistant_mode != running.assistant_mode;
        let agent_changed = next_config.chat.system_prompt != running.system_prompt
            || next_config.chat.max_tool_turns != running.max_tool_turns
            || next_config.chat.agent.repeated_call_limit != running.agent.repeated_call_limit;

        self.ui_font_size = next_config.ui.font_size.clamp(10.0, 28.0);
        self.ui_interface_size = next_config.ui.interface_size.clamp(14.0, 32.0);
        next_config.ui.font_size = self.ui_font_size;
        next_config.ui.interface_size = self.ui_interface_size;
        UiTheme::set_sizes(cx, self.ui_interface_size, self.ui_font_size);
        self.node_panel.update(cx, |panel, cx| {
            panel.set_nesting(next_config.ui.nest_universe_rows);
            cx.notify();
        });
        self.search_panel.update(cx, |_panel, cx| cx.notify());
        self.node_editor.update(cx, |_panel, cx| cx.notify());
        self.setup_panel.update(cx, |_panel, cx| cx.notify());
        self.show_advanced_controls = next_config.ui.show_advanced_controls;
        self.window_controls_left = next_config.ui.window_controls_left;
        self.state.data_file = next_config.data.import_file.clone();
        self.state.schema_dir = next_config.data.schema_dir.clone();
        if backend || self.saved_config.is_some() || restart_required {
            self.saved_config = Some(next_config.clone());
        }
        let active = Arc::make_mut(&mut self.state.app_config);
        crate::settings_view::copy_live_application(active, &next_config);
        if backend && review.is_none() && !self.profile_pending {
            // Even a request-only save can turn a pending factory pair into
            // a custom profile. Late discovery must respect the saved choices.
            active.custom_hardware_profile = next_config.custom_hardware_profile;
            active
                .inactive_backend
                .clone_from(&next_config.inactive_backend);
            active.chat.routing_preference = next_config.chat.routing_preference;
            if external_limit {
                active.lemonade.max_loaded_models = next_config.lemonade.max_loaded_models;
            }
            crate::settings_view::copy_chat_request_options(&mut active.chat, &next_config.chat);
        }
        self.chat_panel.update(cx, |panel, cx| {
            panel.set_request_config(self.state.app_config.clone());
            cx.notify();
        });
        self.search_panel.update(cx, |panel, _| {
            panel.set_app_config(self.state.app_config.clone())
        });
        self.sync_document_search_config(cx);
        self.refresh_native_menus(cx);
        let mut message = String::from("Settings saved.");
        if restart_required {
            message.push_str(" Restart to use the new database directory.");
        }
        if assistant_mode_changed {
            message.push_str(" Assistant mode changes apply on the next turn.");
        }
        if agent_changed {
            message.push_str(" System prompt and tool limit changes apply on the next turn.");
        }
        if external_limit {
            message.push_str(" The external Lemonade server was not changed; manage its max_loaded_models setting on that server.");
        } else if limit_changed {
            self.profile_limit_pending = true;
            if review.is_none() {
                // Capacity alone doesn't grant permission to acquire models.
                if !self.profile_pending {
                    self.profile_discovery_only = true;
                }
                self.restart_live_profile(cx);
            }
        }
        if let Some(review) = review {
            self.request_live_profile(review, cx);
        }
        self.state.data_status = Some(message.clone());
        settings.update(cx, |settings, cx| {
            settings.mark_saved(next_config, message, cx);
        });
        if close_after_save {
            self.close_settings_now(cx);
        }
        cx.notify();
    }

    pub(crate) fn action_context(&self, cx: &App) -> ActionContext {
        let editor = self.node_editor.read(cx);
        let active_details_dirty = editor
            .active_tab
            .and_then(|active| editor.tabs.get(active))
            .is_some_and(|tab| tab.dirty);
        let any_details_dirty = editor.has_dirty_tabs();
        let has_active_details_tab = editor.active_tab.is_some();
        let details_tab_count = editor.tabs.len();

        let snapshot = self.state.snapshot.read();
        let has_data = !snapshot.nodes.is_empty();
        drop(snapshot);

        let left_open = self
            .dock_state
            .is_open(crate::panel_contracts::DockPosition::Left);
        let active_left = self
            .dock_state
            .active_panel(crate::panel_contracts::DockPosition::Left);
        ActionContext {
            show_advanced_controls: self.show_advanced_controls,
            has_schema: self.state.schema_loaded,
            has_data,
            active_details_dirty,
            any_details_dirty,
            has_active_details_tab,
            details_tab_count,
            world_open: left_open && active_left == PanelId::World,
            search_open: left_open && active_left == PanelId::Search,
            document_search_open: left_open && active_left == PanelId::DocumentSearch,
            assistant_open: self
                .dock_state
                .is_open(crate::panel_contracts::DockPosition::Right),
            details_open: self
                .dock_state
                .is_open(crate::panel_contracts::DockPosition::Bottom),
            performance_visible: self.perf_enabled,
        }
    }

    pub(crate) fn refresh_native_menus(&self, cx: &mut App) {
        cx.set_menus(native_menus(&self.action_context(cx)));
    }

    pub(crate) fn sync_dock_presentational_state(&mut self, cx: &mut Context<Self>) {
        let assistant_zoomed = self.dock_state.zoomed_panel() == Some(PanelId::Assistant);
        self.chat_panel
            .update(cx, |panel, _cx| panel.set_zoomed(assistant_zoomed));
    }

    pub(crate) fn schedule_workspace_persist(&mut self, cx: &mut Context<Self>) {
        let state = self.dock_state.clone();
        let path = self.workspace_state_path.clone();
        self.workspace_persist_task = Some(cx.spawn(async move |_this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            if let Err(error) = state.save(&path) {
                tracing::warn!(path = %path.display(), %error, "Workspace UI state was not saved");
            }
        }));
    }

    fn watch_for_interrupt(&mut self, cx: &mut Context<Self>) {
        if self.lemonade_signal.is_some() {
            return;
        }
        let signal = self.state.tokio_rt.spawn(tokio::signal::ctrl_c());
        self.lemonade_signal = Some(signal.abort_handle());
        cx.spawn(async move |this, cx| {
            match signal.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    tracing::warn!(%error, "Could not install the Ctrl-C shutdown handler");
                    return;
                }
                Err(_) => return, // Ordinary quit aborted the waiter.
            }
            // Quit or release can also win after Tokio delivered the signal.
            let Ok(true) = this.read_with(cx, |view, _| view.lemonade_signal.is_some()) else {
                return;
            };
            // Run the normal quit observers synchronously on GPUI, outside
            // the entity borrow. No input can run between cleanup and exit.
            tracing::info!("Ctrl-C received; shutting down the desktop");
            cx.update(App::shutdown);
            std::process::exit(130);
        })
        .detach();
    }

    fn stop_panels_for_exit(&self, cx: &mut App) {
        // Fence publication before joining chat or shutting down the runtime.
        // The window can retain the library beyond the root's release.
        if let Some((library, _)) = &self.pdf_library {
            library.update(cx, |library, _| library.cancel_work());
        }
        if let Some(panel) = &self.document_search {
            panel.update(cx, |view, _| view.cancel_work());
        }
        self.join_chat_for_exit(cx);
    }

    fn join_chat_for_exit(&self, cx: &mut App) {
        self.chat_panel.update(cx, |chat, cx| chat.shutdown_run(cx));
    }

    /// Stop user work and synchronously reap the complete owned Lemonade
    /// process group. `EmbeddedLemonade::shutdown` is idempotent, and taking
    /// the handle makes repeated quit/release paths a cheap no-op.
    fn shutdown_for_exit(&mut self) {
        self.demand_token.cancel();
        self.state.embedding_plan.cancel();
        if let Some((token, _task)) = self.projection_task.take() {
            token.cancel();
        }
        if let Some(cancellation) = self.import_cancellation.take() {
            cancellation.cancel();
        }
        if let Some(task) = self.import_task.take() {
            task.detach();
        }
        if let Some(signal_task) = self.lemonade_signal.take() {
            signal_task.abort();
        }
        if let Some(launch) = self.cpu_launch.take() {
            self.cpu_chat.take();
            if let Err(error) = self.state.tokio_rt.block_on(launch.shutdown()) {
                tracing::error!(%error, "Could not confirm native CPU routing shutdown");
            }
        }
        if let Some(embedded) = self.state.embedded_lemonade.take() {
            tracing::info!("Shutting down owned Lemonade process tree");
            self.state.tokio_rt.block_on(embedded.shutdown());
        }
    }

    /// GPUI window-close guard for client-owned management streams. Closing
    /// setup is safe, but exiting the process would terminate active pulls.
    pub fn should_close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.active_management_operations.is_empty() {
            return true;
        }
        if self.confirmation.is_some() {
            return false;
        }
        let count = self.active_management_operations.len();
        let return_focus = window
            .focused(cx)
            .unwrap_or_else(|| self.graph_canvas.read(cx).focus_handle(cx));
        let modal = cx.new(|_| {
            ConfirmationModal::new(
                "Downloads are still running".to_string(),
                format!(
                    "{count} Lemonade download or backend install operation(s) are still active. Quitting now will stop them."
                ),
                "Quit Anyway".to_string(),
                return_focus,
            )
            .with_cancel_label("Stay")
        });
        let accepted = cx.subscribe(&modal, |this, _modal, _event: &ConfirmationAccepted, cx| {
            this.confirmation = None;
            this._confirmation_subs.clear();
            cx.quit();
        });
        let cancelled = cx.subscribe(
            &modal,
            |this, _modal, _event: &ConfirmationCancelled, cx| {
                this.confirmation = None;
                this._confirmation_subs.clear();
                cx.notify();
            },
        );
        self.confirmation = Some(modal);
        self._confirmation_subs = vec![accepted, cancelled];
        cx.notify();
        false
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        snapshot: GraphSnapshot,
        graph: Arc<KnowledgeGraph>,
        schema_mgr: Arc<SchemaManager>,
        data_file: std::path::PathBuf,
        schema_dir: std::path::PathBuf,
        app_config: Arc<AppConfig>,
        tokio_rt: Arc<tokio::runtime::Runtime>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_profiled(
            snapshot,
            graph,
            schema_mgr,
            data_file,
            schema_dir,
            app_config,
            tokio_rt,
            StartupTimeline::default(),
            None,
            cx,
        )
    }

    /// Production/test construction seam for sharing the launch clock and, in
    /// deterministic tests, bypassing embedded-process discovery with a fake
    /// Lemonade connection.
    #[allow(clippy::too_many_arguments)]
    pub fn new_profiled(
        snapshot: GraphSnapshot,
        graph: Arc<KnowledgeGraph>,
        _schema_mgr: Arc<SchemaManager>,
        data_file: std::path::PathBuf,
        schema_dir: std::path::PathBuf,
        app_config: Arc<AppConfig>,
        tokio_rt: Arc<tokio::runtime::Runtime>,
        startup: StartupTimeline,
        initial_lemonade_connection: Option<Arc<LemonadeConnection>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let path = app_config.storage.db_path.clone();
        Self::workspace(
            snapshot,
            graph,
            data_file,
            schema_dir,
            app_config,
            tokio_rt,
            startup,
            initial_lemonade_connection,
            path,
            Launch::Automatic,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn workspace(
        snapshot: GraphSnapshot,
        graph: Arc<KnowledgeGraph>,
        data_file: std::path::PathBuf,
        schema_dir: std::path::PathBuf,
        app_config: Arc<AppConfig>,
        tokio_rt: Arc<tokio::runtime::Runtime>,
        startup: StartupTimeline,
        initial_lemonade_connection: Option<Arc<LemonadeConnection>>,
        db_path: std::path::PathBuf,
        launch: Launch,
        cx: &mut Context<Self>,
    ) -> Self {
        let _phase = startup.phase("app_view_construct");
        let snapshot_arc = Arc::new(RwLock::new(snapshot));
        let workspace_state_path = DockState::state_path(&db_path);
        let dock_state = DockState::load(&workspace_state_path);
        let ui_font_size = app_config.ui.font_size;
        let ui_interface_size = app_config.ui.interface_size;
        UiTheme::set_sizes(cx, ui_interface_size, ui_font_size);
        let show_advanced_controls = app_config.ui.show_advanced_controls;
        let window_controls_left = app_config.ui.window_controls_left;

        // Build child entities — clone Arc handles before they move into AppState.
        let selection = {
            let _phase = startup.phase("selection_model_construct");
            cx.new(|_cx| SelectionModel::new(snapshot_arc.clone()))
        };
        let avatars = cx.new(|cx| crate::avatar::Avatars::open(&db_path, cx));
        let graph_canvas = {
            let _phase = startup.phase("graph_canvas_construct");
            cx.new(|cx| {
                GraphCanvas::new(
                    snapshot_arc.clone(),
                    graph.clone(),
                    selection.clone(),
                    avatars.clone(),
                    cx,
                )
            })
        };
        let node_panel = {
            let _phase = startup.phase("node_panel_construct");
            cx.new(|cx| {
                let mut panel = NodePanel::new(
                    snapshot_arc.clone(),
                    selection.clone(),
                    graph.clone(),
                    &db_path,
                    cx,
                );
                panel.set_nesting(app_config.ui.nest_universe_rows);
                panel
            })
        };
        cx.subscribe(
            &node_panel,
            |this, _, visibility: &crate::node_panel::GroupVisibility, cx| {
                this.graph_canvas
                    .update(cx, |canvas, cx| canvas.set_groups(visibility.clone(), cx));
            },
        )
        .detach();

        // Subscribe to node panel create/delete events.
        let node_sub_create = cx.subscribe(
            &node_panel,
            |this: &mut Self, _panel, event: &CreateNodeRequest, cx| {
                this.create_node(event, cx);
            },
        );
        let node_sub_delete = cx.subscribe(
            &node_panel,
            |this: &mut Self, _panel, event: &DeleteNodeRequest, cx| {
                this.request_delete_node(event.0, cx);
            },
        );
        let selection_sub = cx.observe(&selection, |this: &mut Self, selection, cx| {
            if selection.read(cx).selected_node_id.is_some() {
                this.dock_state.activate_panel(PanelId::Details);
                this.schedule_workspace_persist(cx);
                cx.notify();
            }
        });
        let search_panel = {
            let _phase = startup.phase("search_panel_construct");
            cx.new(|cx| {
                SearchPanel::new(
                    selection.clone(),
                    graph.clone(),
                    app_config.clone(),
                    tokio_rt.clone(),
                    cx,
                )
            })
        };
        let node_editor = {
            let _phase = startup.phase("node_editor_construct");
            cx.new(|cx| {
                NodeEditorPanel::new(
                    snapshot_arc.clone(),
                    selection.clone(),
                    graph.clone(),
                    avatars,
                    cx,
                )
            })
        };
        // A correction, revert or discard invalidates the previous failure
        // summary. Do not erase a later import or other operation's status.
        let editor_feedback_sub = cx.observe(&node_editor, |this: &mut Self, editor, cx| {
            if let Some(result) = &this.failed_editor_save
                && !result.failures_still_current(editor.read(cx))
            {
                if this.state.data_status == result.user_diagnostic() {
                    this.state.data_status = result.group_save_error.map(str::to_owned);
                    cx.notify();
                }
                this.failed_editor_save = None;
            }
        });
        let close_dirty_tab_sub = cx.subscribe(
            &node_editor,
            |this: &mut Self, _editor, event: &CloseDirtyTabRequested, cx| {
                this.open_dirty_tab_confirmation(event.0, cx);
            },
        );
        let assistant_zoomed = dock_state.zoomed_panel() == Some(PanelId::Assistant);
        let model_owner = cx.weak_entity();
        let chat_panel = {
            let _phase = startup.phase("chat_panel_construct");
            cx.new(|cx| {
                let mut panel = ChatPanel::for_workspace(
                    app_config.chat.system_prompt.clone(),
                    &db_path,
                    tokio_rt.clone(),
                    assistant_zoomed,
                    Some((graph.clone(), selection.clone())),
                    cx,
                );
                panel.set_request_config(app_config.clone());
                panel.model_owner = Some(model_owner);
                panel
            })
        };
        let drain_sub = cx.observe(&chat_panel, |this: &mut Self, _, cx| {
            this.advance_live_profile(cx);
        });
        let chat_demand = cx.subscribe(
            &chat_panel,
            |this: &mut Self, _, _: &crate::chat_panel::ChatDemand, cx| {
                this.check_demand(None, cx);
            },
        );
        let search_demand = cx.subscribe(
            &search_panel,
            |this: &mut Self, _, _: &crate::search_panel::SearchDemand, cx| {
                this.check_demand(None, cx);
            },
        );
        let connect_sub = cx.subscribe(
            &chat_panel,
            |this: &mut Self, _panel, _ev: &ConnectRequested, cx| {
                this.do_init_lemonade(cx);
            },
        );
        let assistant_zoom_sub = cx.subscribe(
            &chat_panel,
            |this: &mut Self, _panel, _event: &ToggleAssistantZoomRequested, cx| {
                this.dock_state.toggle_zoom(PanelId::Assistant);
                this.sync_dock_presentational_state(cx);
                this.schedule_workspace_persist(cx);
                cx.notify();
            },
        );

        let schema_loaded = graph
            .get_schema_manager()
            .list_schemas()
            .map(|names| names.iter().any(|name| name != "default"))
            .unwrap_or(false);
        let setup_timeline = startup.clone();
        let setup_panel = cx.new(|_cx| {
            SetupPanel::new(
                LemonadeOwnership::External,
                &LemonadeServerCatalog::default(),
                &app_config,
            )
            .with_schema_loaded(schema_loaded)
            .with_startup_timeline(setup_timeline)
        });
        let setup_requested = cx.subscribe(
            &setup_panel,
            |this: &mut Self, _panel, request: &SetupRequested, cx| {
                this.do_provision_lemonade(request.clone(), cx);
            },
        );
        let setup_recheck = cx.subscribe(
            &setup_panel,
            |this: &mut Self, _panel, _: &SetupRecheck, cx| this.do_refresh_lemonade_setup(cx),
        );
        let setup_backend_install = cx.subscribe(
            &setup_panel,
            |this: &mut Self, _panel, request: &SetupBackendInstallRequested, cx| {
                this.do_install_lemonade_backend(request.clone(), cx);
            },
        );
        let cache_requested = cx.subscribe(
            &setup_panel,
            |this: &mut Self, _, request: &crate::setup_panel::CacheRequested, cx| {
                this.cache_model(request.clone(), cx);
            },
        );
        let setup_download = cx.subscribe(
            &setup_panel,
            |this: &mut Self, _panel, request: &SetupDownloadRequested, cx| {
                this.do_control_lemonade_download(request.clone(), cx);
            },
        );
        let setup_closed = cx.subscribe(
            &setup_panel,
            |this: &mut Self, _panel, event: &SetupClosed, cx| {
                if matches!(event, SetupClosed::ContinueOffline) && !this.state.schema_loaded {
                    this.open_world_setup(cx);
                }
                cx.notify();
            },
        );

        let mut state = AppState::new(
            graph,
            snapshot_arc,
            data_file,
            schema_dir,
            app_config,
            tokio_rt,
        );
        let cpu_external = state.app_config.manual_routing_preference.is_some()
            && initial_lemonade_connection.is_some();
        if state.app_config.manual_routing_preference.is_none() {
            state.lemonade_connection = initial_lemonade_connection;
        } else {
            state.embedding_status = Some(
                "Keyword search only in native CPU routing. Existing vectors are kept.".into(),
            );
        }

        // GPUI only polls asynchronous quit observers for 100 ms. Perform the
        // owned-process shutdown synchronously in the observer callback so the
        // model unload and child reap are allowed to complete. AppView::drop
        // repeats this idempotent cleanup because closing the last window can
        // release the root entity independently of this subscription.
        // Closing the last window can release AppView before the quit
        // observer fires. Its Drop reaps Lemonade while it still owns the
        // panels: cancel document work and join chat while an App is available.
        cx.on_release(|this: &mut Self, app| this.stop_panels_for_exit(app))
            .detach();
        let app_quit_sub = cx.on_app_quit(|this, cx| {
            this.stop_panels_for_exit(cx);
            this.shutdown_for_exit();
            async {}
        });

        let reopened = matches!(launch, Launch::Open);
        let first_run = !reopened && !state.schema_loaded && state.snapshot.read().nodes.is_empty();
        let mut view = Self {
            first_run,
            reopened,
            bootstrap: onboarding::Bootstrap::default(),
            state,
            graph_canvas,
            node_panel,
            search_panel,
            document_search: None,
            node_editor,
            chat_panel,
            setup_panel,
            lemonade_init_state: LemonadeInitState::Offline,
            lemonade_init_generation: 0,
            saved_config: None,
            setup_installing: false,
            profile_limit_pending: false,
            profile_revision: 0,
            demand_token: CancellationToken::new(),
            acquisition_issues: vec![],
            active_routes: None,
            pending_sweep: None,
            profile_pending: false,
            profile_discovery_only: false,
            profile_review: None,
            lemonade_init_started: std::time::Instant::now(),
            cpu_launch: None,
            cpu_chat: None,
            cpu_status: "Qualifying private native CPU chat…".into(),
            cpu_external,
            startup,
            selection,
            menu: None,
            workspace_actions: cx.focus_handle(),
            file_menu_button_focus: cx.focus_handle().tab_stop(true),
            view_menu_button_focus: cx.focus_handle().tab_stop(true),
            menu_anchors: Rc::new(Cell::new([
                point(px(0.0), px(0.0)),
                point(px(0.0), px(0.0)),
            ])),
            window_control_focus: WindowControlFocusHandles {
                minimize: cx.focus_handle(),
                maximize: cx.focus_handle(),
                close: cx.focus_handle(),
            },
            backend_tab: false,
            application_tab: false,
            world_setup: None,
            _world_setup_subs: vec![],
            active_world_canvas_view: WorldCanvasViewId::Connections,
            canvas_tab_scroll: gpui::ScrollHandle::new(),
            settings_view: None,
            _settings_subs: vec![],
            ui_font_size,
            ui_interface_size,
            show_advanced_controls,
            window_controls_left,
            dock_state,
            last_region_focus: HashMap::new(),
            last_selected_panel: None,
            workspace_state_path,
            workspace_persist_task: None,
            import_cancellation: None,
            import_task: None,
            projection_task: None,
            keyword_status: None,
            failed_editor_save: None,
            import_generation: 0,
            previous_schemas: None,
            pdf_library: None,
            readers: Vec::new(),
            path_picker: None,
            _path_picker_subs: vec![],
            confirmation: None,
            pending_destructive_action: None,
            _confirmation_subs: vec![],
            _node_subs: vec![
                node_sub_create,
                node_sub_delete,
                selection_sub,
                close_dirty_tab_sub,
                editor_feedback_sub,
                drain_sub,
                connect_sub,
                chat_demand,
                search_demand,
                assistant_zoom_sub,
                setup_requested,
                setup_recheck,
                setup_backend_install,
                setup_download,
                cache_requested,
                setup_closed,
            ],
            _app_quit_sub: app_quit_sub,
            lemonade_signal: None,
            _graph_change_task: None,
            snapshot_refresh: Default::default(),
            _management_event_task: None,
            active_management_operations: HashSet::new(),
            perf_enabled: false,
            last_frame_cost_us: 0,
            frame_times_us: FrameTimeRing::default(),
        };

        let mut graph_changes = view.state.graph.subscribe_changes();
        if view.state.graph.search_pending().unwrap_or(true) {
            view.keyword_status = Some(KeywordStatus::Retry);
        }
        view._graph_change_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let (receiver, event) = cx
                    .background_executor()
                    .spawn(async move {
                        let event = graph_changes.recv().await;
                        (graph_changes, event)
                    })
                    .await;
                graph_changes = receiver;
                let mut batch = GraphChangeBatch::new();
                match event {
                    Ok(change) => batch.push(change),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        batch.lagged(skipped);
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }

                // Imports and agent tool chains can commit bursts of changes.
                // One frame-sized debounce turns them into one snapshot refresh.
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(16))
                    .await;
                loop {
                    match graph_changes.try_recv() {
                        Ok(change) => batch.push(change),
                        Err(tokio::sync::broadcast::error::TryRecvError::Lagged(skipped)) => {
                            batch.lagged(skipped);
                        }
                        Err(_) => break,
                    }
                }
                if this
                    .update(cx, |view: &mut AppView, cx| {
                        let lagged_messages = batch.lagged_messages;
                        if lagged_messages > 0 {
                            view.state.graph_event_lag_events =
                                view.state.graph_event_lag_events.saturating_add(1);
                            view.state.graph_event_lagged_messages = view
                                .state
                                .graph_event_lagged_messages
                                .saturating_add(lagged_messages);
                            tracing::warn!(
                                lagged_messages,
                                lag_events = view.state.graph_event_lag_events,
                                lagged_total = view.state.graph_event_lagged_messages,
                                recovery = "full_snapshot_refresh",
                                "Graph change receiver lagged"
                            );
                        }
                        view.refresh_graph_changes(batch, cx);
                    })
                    .is_err()
                {
                    return;
                }
            }
        }));

        let mut management_events = view.state.management_events.subscribe();
        view._management_event_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let event = match management_events.recv().await {
                    Ok(event) => event,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "Lemonade management UI event receiver lagged");
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                };
                if this
                    .update(cx, |view: &mut AppView, cx| {
                        if event.is_terminal() {
                            view.active_management_operations.remove(&event.target);
                        } else {
                            view.active_management_operations
                                .insert(event.target.clone());
                        }
                        let progress = event
                            .progress_percent
                            .map(|percent| format!(" · {percent:.0}%"))
                            .unwrap_or_default();
                        view.state.management_status = Some(match event.kind {
                            ManagementEventKind::Progress => {
                                format!("Preparing {}{progress}", event.target)
                            }
                            ManagementEventKind::Complete => format!("{} finished", event.target),
                            ManagementEventKind::Failed => {
                                format!("{} failed", event.target)
                            }
                        });
                        view.setup_panel.update(cx, |panel, cx| {
                            panel.apply_management_progress(&event);
                            cx.notify();
                        });
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
        }));

        if view
            .dock_state
            .active_panel(crate::panel_contracts::DockPosition::Left)
            == PanelId::DocumentSearch
            && !view.ensure_document_search(cx)
        {
            view.dock_state.activate_panel(PanelId::World);
        }
        view.refresh_native_menus(cx);
        if let Launch::Create(modal) = launch {
            let owner = cx.weak_entity();
            modal.update(cx, |form, _| form.attach(owner, db_path));
            view.attach_world_setup(modal, cx);
        } else if first_run {
            view.open_world_setup(cx);
        }
        // Only a brand-new local profile waits for the world choice. Keep
        // configured clients and injected connections on their normal startup.
        if !first_run
            || !onboarding::needs_starter_defaults(&view.state.app_config)
            || view.state.lemonade_connection.is_some()
            || view.uses_cpu_routing()
        {
            view.do_init_lemonade(cx);
        }
        view
    }

    pub(crate) fn do_clear_data(&mut self, cx: &mut Context<Self>) {
        match self.state.graph.clear_data() {
            Ok(()) => {
                if let Some((token, _task)) = self.projection_task.take() {
                    token.cancel();
                }
                self.keyword_status = None;
                self.state.data_status = Some("Data cleared.".to_string());
                cx.notify();
            }
            Err(e) => {
                self.state.data_status = Some(format!("Clear failed: {e}"));
                cx.notify();
            }
        }
    }

    pub(crate) fn request_clear_data(&mut self, window: &Window, cx: &mut Context<Self>) {
        let return_focus = window
            .focused(cx)
            .unwrap_or_else(|| self.graph_canvas.read(cx).focus_handle(cx));
        self.open_confirmation(
            DestructiveAction::ClearData,
            "Clear all data",
            "Delete every universe item, relationship, text chunk, and saved canvas position? This cannot be undone.",
            "Clear Data",
            return_focus,
            cx,
        );
    }

    pub(crate) fn request_clear_schema(&mut self, window: &Window, cx: &mut Context<Self>) {
        let focus = window
            .focused(cx)
            .unwrap_or_else(|| self.graph_canvas.read(cx).focus_handle(cx));
        self.review_schemas(
            self.state.graph.preview_clear_schemas(),
            "Clear all schemas",
            focus,
            cx,
        );
    }

    fn request_delete_node(&mut self, node_id: ObjectId, cx: &mut Context<Self>) {
        let node_name = self
            .state
            .snapshot
            .read()
            .nodes
            .iter()
            .find(|node| node.id == node_id)
            .map(|node| node.name.clone())
            .unwrap_or_else(|| node_id.to_string());
        self.open_confirmation(
            DestructiveAction::DeleteNode(node_id),
            "Delete node",
            &format!(
                "Delete “{node_name}” and its connected relationships and text chunks? This cannot be undone."
            ),
            "Delete Node",
            self.node_panel.read(cx).focus_handle(cx),
            cx,
        );
    }

    fn open_confirmation(
        &mut self,
        action: DestructiveAction,
        title: &str,
        message: &str,
        confirm_label: &str,
        return_focus: FocusHandle,
        cx: &mut Context<Self>,
    ) {
        let modal = cx.new(|_| {
            ConfirmationModal::new(
                title.to_string(),
                message.to_string(),
                confirm_label.to_string(),
                return_focus,
            )
        });
        let accepted = cx.subscribe(&modal, |this, _modal, _event: &ConfirmationAccepted, cx| {
            let action = this.pending_destructive_action.take();
            this.confirmation = None;
            this._confirmation_subs.clear();
            if let Some(action) = action {
                this.execute_destructive_action(action, cx);
            } else {
                cx.notify();
            }
        });
        let cancelled = cx.subscribe(
            &modal,
            |this, _modal, _event: &ConfirmationCancelled, cx| {
                this.pending_destructive_action = None;
                this.confirmation = None;
                this._confirmation_subs.clear();
                cx.notify();
            },
        );
        self.pending_destructive_action = Some(action);
        self.confirmation = Some(modal);
        self._confirmation_subs = vec![accepted, cancelled];
        cx.notify();
    }

    fn open_dirty_tab_confirmation(&mut self, index: usize, cx: &mut Context<Self>) {
        let return_focus = self.node_editor.read(cx).focus_handle(cx);
        let modal = cx.new(|_| {
            ConfirmationModal::new(
                "Save changes before closing?".to_string(),
                "This Details tab has unsaved changes.".to_string(),
                "Save Changes".to_string(),
                return_focus,
            )
            .with_alternative("Don't Save")
            .non_destructive()
        });
        let accepted = cx.subscribe(
            &modal,
            move |this, _modal, _event: &ConfirmationAccepted, cx| {
                this.confirmation = None;
                this._confirmation_subs.clear();
                this.save_and_close_editor_tab(index, cx);
            },
        );
        let discarded = cx.subscribe(
            &modal,
            move |this, _modal, _event: &ConfirmationAlternative, cx| {
                this.confirmation = None;
                this._confirmation_subs.clear();
                this.node_editor
                    .update(cx, |editor, cx| editor.close_tab(index, cx));
                cx.notify();
            },
        );
        let cancelled = cx.subscribe(
            &modal,
            |this, _modal, _event: &ConfirmationCancelled, cx| {
                this.confirmation = None;
                this._confirmation_subs.clear();
                cx.notify();
            },
        );
        self.pending_destructive_action = None;
        self.confirmation = Some(modal);
        self._confirmation_subs = vec![accepted, discarded, cancelled];
        cx.notify();
    }

    fn request_close_active_editor_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.node_editor.read(cx).active_tab else {
            return;
        };
        if self
            .node_editor
            .read(cx)
            .tabs
            .get(index)
            .is_some_and(|tab| tab.dirty)
        {
            self.open_dirty_tab_confirmation(index, cx);
        } else {
            self.node_editor
                .update(cx, |editor, cx| editor.close_tab(index, cx));
            self.node_editor.read(cx).focus_handle(cx).focus(window, cx);
        }
    }

    fn execute_destructive_action(&mut self, action: DestructiveAction, cx: &mut Context<Self>) {
        match action {
            DestructiveAction::DeleteNode(node_id) => self.delete_node_by_id(node_id, cx),
            DestructiveAction::ClearData => self.do_clear_data(cx),
        }
    }

    pub(crate) fn do_import_data(&mut self, cx: &mut Context<Self>) {
        if !self.state.schema_loaded {
            self.state.data_status = Some("Import schema before importing data.".to_string());
            tracing::info!(
                ui_action = "import_data",
                phase = "blocked_no_schema",
                "UI action blocked"
            );
            cx.notify();
            return;
        }

        let graph = self.state.graph.clone();
        let data_file = self.state.data_file.clone();
        if let Some(previous) = self.import_cancellation.take() {
            previous.supersede();
        }
        if let Some(previous) = self.import_task.take() {
            // Observe token-driven termination without allowing the old import
            // to update this generation's UI state.
            previous.detach();
        }
        self.import_generation = self.import_generation.wrapping_add(1);
        let generation = self.import_generation;
        let cancellation = CancellationToken::new();
        self.import_cancellation = Some(cancellation.clone());
        tracing::info!(
            ui_action = "import_data",
            phase = "clicked",
            data_file = %data_file.display(),
            "UI action started"
        );

        self.state.data_status = Some("Importing…".to_string());
        cx.notify();

        let task = cx.spawn(async move |this, cx| {
            let import_start = std::time::Instant::now();
            let result = u_forge_core::ingest::import_data_only_with_cancellation(
                &graph,
                &data_file,
                cancellation.clone(),
            )
            .await;
            let import_duration_ms = import_start.elapsed().as_millis() as u64;
            tracing::info!(
                ui_action = "import_data",
                phase = "core_import_finished",
                duration_ms = import_duration_ms,
                success = result.is_ok(),
                "UI action phase finished"
            );

            this.update(cx, |view: &mut AppView, cx| {
                if generation != view.import_generation {
                    return;
                }
                view.import_cancellation = None;
                match result {
                    Ok(stats) => {
                        let reused = if stats.objects_reused > 0 {
                            format!(", {} nodes reused", stats.objects_reused)
                        } else {
                            String::new()
                        };
                        let dropped = if stats.dropped_properties > 0 {
                            format!(", {} fields dropped", stats.dropped_properties)
                        } else {
                            String::new()
                        };
                        let skipped_nodes = if stats.object_records_skipped > 0 {
                            format!(", {} nodes skipped", stats.object_records_skipped)
                        } else {
                            String::new()
                        };
                        let skipped_edges = if stats.edge_records_skipped > 0 {
                            format!(", {} relationships skipped", stats.edge_records_skipped)
                        } else {
                            String::new()
                        };
                        let diagnostics = stats
                            .diagnostics_path
                            .as_ref()
                            .map(|path| format!(", diagnostics: {}", path.display()))
                            .unwrap_or_default();
                        view.state.data_status = Some(format!(
                            "Import done — {} universe items, {} relationships{}{}{}{}{}",
                            stats.objects_created,
                            stats.relationships_created,
                            reused,
                            dropped,
                            skipped_nodes,
                            skipped_edges,
                            diagnostics
                        ));
                        // Committed import mutations flow through the graph subscriber.
                        cx.notify();
                        // Trigger embedding after successful import.
                        view.run_embedding_plan(true, cx);
                    }
                    Err(_) if cancellation.is_cancelled() => {
                        view.state.data_status = Some("Import cancelled.".to_string());
                        cx.notify();
                    }
                    Err(e) => {
                        view.state.data_status = Some(format!("Import failed: {e}"));
                        cx.notify();
                    }
                }
            })
            .ok();
        });
        self.import_task = Some(task);
    }

    fn sync_document_search_config(&self, cx: &mut Context<Self>) {
        if let Some(panel) = &self.document_search {
            panel.update(cx, |view, _| {
                view.search_config = (&self.state.app_config.chat).into()
            });
        }
    }

    fn set_library_queues(
        &self,
        queue: Option<u_forge_core::queue::InferenceQueue>,
        hq: Option<u_forge_core::queue::InferenceQueue>,
        cx: &mut Context<Self>,
    ) {
        self.chat_panel.update(cx, |panel, _| {
            panel.library_standard = queue.clone().map(Arc::new);
            panel.macro_hq = hq.clone().map(Arc::new);
        });
        if let Some(panel) = &self.document_search {
            panel.update(cx, |view, cx| {
                view.set_queues(queue.clone(), hq.clone(), cx)
            });
        }
        if let Some((library, _)) = &self.pdf_library {
            library.update(cx, |library, cx| library.set_queues(queue, hq, cx));
        }
    }

    fn ensure_document_search(&mut self, cx: &mut Context<Self>) -> bool {
        if self.document_search.is_some() {
            return true;
        }
        match u_forge_core::UserPaths::discover()
            .and_then(|paths| self.mount_document_search(paths.data_dir, cx))
        {
            Ok(()) => true,
            Err(error) => {
                self.state.data_status = Some(format!("Could not open Document Search: {error}"));
                false
            }
        }
    }

    pub(crate) fn mount_document_search(
        &mut self,
        data_dir: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let world = self.state.graph.world_id()?;
        let runtime = self.state.tokio_rt.handle().clone();
        let owner = cx.weak_entity();
        self.document_search = Some(cx.new(|cx| {
            let mut panel = crate::pdf_library::Search::new(data_dir, world, runtime, cx);
            panel.owner = Some(owner);
            panel.search_config = (&self.state.app_config.chat).into();
            if self.active_routes.is_some() && !self.profile_pending {
                panel.set_queues(
                    self.state.inference_queue.clone(),
                    self.state.hq_queue.clone(),
                    cx,
                );
            }
            panel
        }));
        Ok(())
    }

    fn open_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_current_region_focus(window, cx);
        if self.pdf_library.is_none() {
            let paths = match u_forge_core::UserPaths::discover() {
                Ok(paths) => paths,
                Err(error) => {
                    self.state.data_status =
                        Some(format!("Could not open Document Library: {error}"));
                    cx.notify();
                    return;
                }
            };
            if let Err(error) = self.open_library_in(paths.data_dir, cx) {
                self.state.data_status =
                    Some(format!("Could not identify the active universe: {error}"));
                cx.notify();
                return;
            }
        }
        self.restore_docks(cx);
        self.active_world_canvas_view = WorldCanvasViewId::DocumentLibrary;
        self.canvas_tab_scroll
            .scroll_to_item(self.canvas_tab_index());
        let focus = self.region_focus_handle(FocusRegion::WorldCanvas, cx);
        window.defer(cx, move |window, cx| focus.focus(window, cx));
        cx.notify();
    }

    /// Pass the edition and hit from the same search snapshot. The search
    /// owner keeps the results and scroll handle; no re-query on return.
    pub(crate) fn open_document(
        &mut self,
        data_dir: std::path::PathBuf,
        edition: u_forge_documents::Edition,
        citation: Option<u_forge_documents::Passage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = self
            .readers
            .iter()
            .find(|reader| {
                let open = &reader.read(cx).edition;
                open.source == edition.source && open.publication == edition.publication
            })
            .cloned();
        let reader = match existing {
            Some(reader) => {
                if citation.is_none() {
                    // Read in management always opens Markdown, even if this
                    // tab was left on a PDF page. Keep its reading position.
                    reader.update(cx, |r, cx| r.back_to_passage(cx));
                    self.focus_reader(reader.entity_id(), window, cx);
                    return;
                }
                reader
            }
            None => {
                let reader = cx.new(|cx| {
                    crate::pdf_library::Reader::new(
                        data_dir,
                        edition,
                        self.state.tokio_rt.handle().clone(),
                        cx,
                    )
                });
                self.readers.push(reader.clone());
                reader
            }
        };
        reader.update(cx, |r, cx| r.open(citation, cx));
        self.focus_reader(reader.entity_id(), window, cx);
    }

    fn focus_reader(&mut self, id: gpui::EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reader) = self.readers.iter().find(|r| r.entity_id() == id) else {
            return;
        };
        reader.update(cx, |r, cx| r.revalidate(cx));
        self.remember_current_region_focus(window, cx);
        self.restore_docks(cx);
        self.active_world_canvas_view = WorldCanvasViewId::DocumentReader(id);
        self.canvas_tab_scroll
            .scroll_to_item(self.canvas_tab_index());
        let focus = self.region_focus_handle(FocusRegion::WorldCanvas, cx);
        window.defer(cx, move |window, cx| focus.focus(window, cx));
        cx.notify();
    }

    fn close_reader(&mut self, id: gpui::EntityId, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_world_canvas_view == WorldCanvasViewId::DocumentReader(id) {
            if self.pdf_library.is_some() {
                self.open_library(window, cx);
            } else {
                self.show_connections(window, cx);
            }
        }
        self.readers.retain(|r| r.entity_id() != id);
        cx.notify();
    }

    fn close_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((library, _)) = self.pdf_library.take() {
            library.update(cx, |library, _| library.cancel_work());
        }
        if self.active_world_canvas_view == WorldCanvasViewId::DocumentLibrary {
            self.show_connections(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn open_library_in(
        &mut self,
        data_dir: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<Entity<crate::pdf_library::LibraryView>> {
        let world = self.state.graph.world_id()?;
        let runtime = self.state.tokio_rt.handle().clone();
        let owner = cx.weak_entity();
        let library = cx.new(|cx| {
            let mut library = crate::pdf_library::LibraryView::new(data_dir, world, runtime, cx);
            library.owner = Some(owner);
            // Only the installed ordinary profile, not an early bootstrap or
            // retiring queue. Activation can finish while the tab is open.
            if self.active_routes.is_some() && !self.profile_pending {
                library.set_queues(
                    self.state.inference_queue.clone(),
                    self.state.hq_queue.clone(),
                    cx,
                );
            }
            library
        });
        let pick = cx.subscribe(
            &library,
            |app, library, request: &crate::pdf_library::PickPdf, cx| {
                app.show_path_picker(
                    PathPickerKind::Pdf {
                        replace: request.replace,
                    },
                    PickerMode::File,
                    &request.title,
                    "",
                    library.focus_handle(cx),
                    cx,
                );
            },
        );
        self.pdf_library = Some((library.clone(), pick));
        self.active_world_canvas_view = WorldCanvasViewId::DocumentLibrary;
        cx.notify();
        Ok(library)
    }

    fn open_world_setup(&mut self, cx: &mut Context<Self>) {
        if self.reopened || self.state.schema_loaded || self.world_setup.is_some() {
            return;
        }
        let paths = crate::startup::import_paths(&self.state.schema_dir, &self.state.data_file);
        // Initial import commits authored data and FTS even with no inference queue.
        let owner = cx.weak_entity();
        let modal = cx.new(|cx| {
            let mut form = WorldSetupModal::new(
                &paths.schema_dir.to_string_lossy(),
                &paths.import_file.to_string_lossy(),
                cx,
            );
            if self.first_run {
                form.first_launch(owner, self.startup.clone(), cx);
            }
            form
        });
        self.attach_world_setup(modal, cx);
    }

    fn attach_world_setup(&mut self, modal: Entity<WorldSetupModal>, cx: &mut Context<Self>) {
        let create = cx.subscribe(
            &modal,
            |this: &mut Self, _modal, request: &WorldCreateRequested, cx| {
                this.do_create_world(request.clone(), cx);
            },
        );
        let import = cx.subscribe(
            &modal,
            |this, modal, request: &WorldHandoffRequested, cx| {
                this.create_world(WorldCreation::Handoff(request.0.clone()), modal, cx);
            },
        );
        let close = cx.subscribe(
            &modal,
            |this: &mut Self, _modal, _event: &WorldSetupClosed, cx| {
                this.world_setup = None;
                this._world_setup_subs.clear();
                cx.notify();
            },
        );
        let start = cx.subscribe(&modal, |this: &mut Self, _, action: &StartWorld, cx| {
            this.world_setup = None;
            this._world_setup_subs.clear();
            this.start_world(*action, cx);
        });
        self.world_setup = Some(modal);
        self._world_setup_subs = vec![create, import, close, start];
        cx.notify();
    }

    fn do_create_world(&mut self, request: WorldCreateRequested, cx: &mut Context<Self>) {
        let Some(modal) = self.world_setup.clone() else {
            return;
        };

        let preview = WorldSetupModal::load_schema(&request.schema_dir)
        .and_then(|definition| self.state.graph.preview_imported_schemas(definition))
        .and_then(|preview| {
            anyhow::ensure!(
                preview.is_bootstrap(),
                "Existing universe: close setup and use File → Import Schema to review the replacement."
            );
            Ok(preview)
        });
        let preview = match preview {
            Ok(preview) => preview,
            Err(error) => {
                modal.update(cx, |modal, cx| {
                    modal.set_busy(false, format!("Universe creation failed: {error:#}"), cx)
                });
                return;
            }
        };

        // Bundled paths can be temporary AppImage mounts. Only user-selected
        // imports change the editable path defaults.
        if !modal.read(cx).using_bundled_paths() && !self.save_world_paths(&request, &modal, cx) {
            return;
        }
        self.create_world(WorldCreation::Setup(preview, request.data_file), modal, cx);
    }

    fn save_world_paths(
        &mut self,
        request: &WorldCreateRequested,
        modal: &Entity<WorldSetupModal>,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut next_config = self.saved_settings().clone();
        next_config.data.schema_dir = request.schema_dir.clone();
        if let Some(data_file) = &request.data_file {
            next_config.data.import_file = data_file.clone();
        }
        if self.settings_view.as_ref().is_some_and(|settings| {
            settings
                .read(cx)
                .world_paths_conflict(self.saved_settings(), &next_config)
        }) {
            modal.update(cx, |modal, cx| {
                modal.set_busy(false, "Universe paths conflict with unsaved edits. Close this dialog and save or discard the path edits in Application Settings first.", cx)
            });
            return false;
        }
        if !self.uses_cpu_routing() {
            // A schema-only import preserves the latest import_file on disk.
            // Carry it forward too, or discovery's next save restores our stale copy.
            let saved = self
                .saved_settings()
                .persist_world_paths(&next_config.data)
                .and_then(|path| AppConfig::load(&path));
            match saved {
                Ok(saved) => next_config.data = saved.data,
                Err(error) => {
                    modal.update(cx, |modal, cx| {
                        modal.set_busy(false, format!("Could not save universe paths: {error}"), cx)
                    });
                    return false;
                }
            }
        }
        if let Some(settings) = &self.settings_view {
            settings.update(cx, |view, cx| {
                view.rebase_world_paths(self.saved_settings(), &next_config, cx)
            });
        }
        self.state.schema_dir = next_config.data.schema_dir.clone();
        self.state.data_file = next_config.data.import_file.clone();
        Arc::make_mut(&mut self.state.app_config).data = next_config.data.clone();
        if self.saved_config.is_some() {
            self.saved_config = Some(next_config);
        }
        true
    }

    fn create_world(
        &mut self,
        creation: WorldCreation,
        modal: Entity<WorldSetupModal>,
        cx: &mut Context<Self>,
    ) {
        if let Some(previous) = self.import_cancellation.take() {
            previous.supersede();
        }
        if let Some(previous) = self.import_task.take() {
            previous.detach();
        }
        self.import_generation = self.import_generation.wrapping_add(1);
        let generation = self.import_generation;
        let cancellation = CancellationToken::new();
        self.import_cancellation = Some(cancellation.clone());
        let graph = self.state.graph.clone();
        modal.update(cx, |modal, cx| {
            modal.set_busy(true, "Creating universe…", cx)
        });

        let task = cx.spawn(async move |this, cx| {
            use u_forge_core::ingest::pipeline;
            let (handoff, result) = match creation {
                WorldCreation::Setup(preview, data_file) => {
                    let manifest = data_file.as_deref().is_some_and(u_forge_core::graph::handoff::is_world_manifest);
                    (manifest, pipeline::create_world(&graph, &preview, data_file.as_deref(), &cancellation).await)
                }
                WorldCreation::Handoff(manifest) => {
                    let result = cx.background_executor().spawn(async move {
                        pipeline::import_world_handoff(&graph, &manifest, &cancellation)
                            .map(|(previous, stats)| (previous, stats.map(Some)))
                    }).await;
                    (true, result)
                }
            };
            this.update(cx, |view: &mut AppView, cx| {
                if generation != view.import_generation {
                    return;
                }
                view.import_cancellation = None;
                match result {
                    Ok((previous, stats)) => {
                        view.previous_schemas = Some(previous);
                        let imported_data = matches!(stats, Ok(Some(_)));
                        view.state.schema_loaded = true;
                        view.setup_panel
                            .update(cx, |panel, _cx| panel.set_schema_loaded(true));
                        let failed = stats.is_err();
                        let notice = match stats {
                            Ok(Some(stats)) => format!(
                                "Universe created\nImported {} items and {} relationships.",
                                stats.objects_created, stats.relationships_created
                            ),
                            Ok(None) => "Empty universe created".to_string(),
                            Err(error) if handoff => format!("Universe created; search indexing failed: {error:#}."),
                            Err(error) => format!("Definitions applied; data import failed: {error:#}. Retry via File → Import Data."),
                        };
                        view.state.data_status = Some(notice.clone());
                        let show_ready = view.world_setup.as_ref().is_some_and(|form| form.update(cx, |form, cx| {
                            form.world_created(&view.state.graph, if failed { notice } else { String::new() }, cx)
                        }));
                        if !show_ready {
                            view.world_setup = None;
                            view._world_setup_subs.clear();
                        }
                        if view.first_run && !view.uses_cpu_routing()
                            && view.lemonade_init_state == LemonadeInitState::Offline
                        {
                            view.do_init_lemonade(cx);
                        } else if imported_data {
                            // A supplied connection may have activated Standard
                            // before the user picked Demo, with later pulls still running.
                            if view.first_run && view.lemonade_init_state == LemonadeInitState::CapabilitiesLoading
                                && view.state.inference_queue.as_ref().is_some_and(|q| q.has_embedding())
                            {
                                view.dispatch_embedding_plan(true, cx);
                            } else {
                                view.run_embedding_plan(true, cx);
                            }
                        }
                    }
                    Err(error) => {
                        if let Some(modal) = &view.world_setup {
                            modal.update(cx, |modal, cx| {
                                modal.set_busy(false, format!("Universe creation failed: {error}"), cx)
                            });
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.import_task = Some(task);
    }

    pub(crate) fn do_import_data_picker(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let paths = crate::startup::import_paths(&self.state.schema_dir, &self.state.data_file);
        let initial = paths.import_file.to_string_lossy();
        self.open_path_picker(
            PathPickerKind::DataFile,
            PickerMode::File,
            "Import Data",
            &initial,
            window,
            cx,
        );
    }

    pub(crate) fn do_import_schema_picker(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let initial =
            crate::startup::import_paths(&self.state.schema_dir, &self.state.data_file).schema_dir;
        self.open_path_picker(
            PathPickerKind::SchemaDir,
            PickerMode::Schema,
            "Import Schema",
            &initial.to_string_lossy(),
            window,
            cx,
        );
    }

    fn open_path_picker(
        &mut self,
        kind: PathPickerKind,
        mode: PickerMode,
        title: &str,
        initial_path: &str,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let return_focus = window
            .focused(cx)
            .unwrap_or_else(|| self.graph_canvas.read(cx).focus_handle(cx));
        self.show_path_picker(kind, mode, title, initial_path, return_focus, cx);
    }

    fn show_path_picker(
        &mut self,
        kind: PathPickerKind,
        mode: PickerMode,
        title: &str,
        initial_path: &str,
        return_focus: FocusHandle,
        cx: &mut Context<Self>,
    ) {
        let pdf_groups = if matches!(kind, PathPickerKind::Pdf { replace: None }) {
            self.pdf_library
                .as_ref()
                .map(|(view, _)| view.read(cx).groups.clone())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let modal = cx.new(|cx| {
            let label = match kind {
                PathPickerKind::SchemaDir => "Preview",
                PathPickerKind::Pdf { replace: Some(_) } => "Replace document",
                _ => title,
            };
            let mut picker =
                PathPickerModal::new(mode, title, label, initial_path, return_focus.clone(), cx);
            picker.offer_previous = matches!(kind, PathPickerKind::SchemaDir) && self.previous_schemas.is_some();
            picker.pdf_groups = pdf_groups;
            picker.description = match kind {
                PathPickerKind::WorldExportDir => Some("Choose a folder. Export Universe saves the committed rules and facts, including secrets, in a new subfolder."),
                PathPickerKind::Pdf { replace: Some(_) } => Some("Browse or paste a path (PDF, EPUB, MD, TXT, DOCX, ODT, RTF, HTML, CSV or XLSX). Words keeps using the current edition until the replacement is complete."),
                PathPickerKind::Pdf { replace: None } => Some("Browse or paste a path (PDF, EPUB, MD, TXT, DOCX, ODT, RTF, HTML, CSV or XLSX). Only subscribed universes can search the group."),
                _ => None,
            };
            picker
        });

        let focus = return_focus.clone();
        let previous_sub = cx.subscribe(
            &modal,
            move |this, _, _: &crate::path_picker::PreviousRequested, cx| {
                this.path_picker = None;
                this._path_picker_subs.clear();
                if let Some(previous) = &this.previous_schemas {
                    let preview = this.state.graph.preview_previous_schemas(previous);
                    this.review_schemas(preview, "Return to previous schemas", focus.clone(), cx);
                }
            },
        );

        let confirm_sub = cx.subscribe(&modal, move |this, modal, event: &PathConfirmed, cx| {
            let path = event.0.clone();
            match this.path_picker.as_ref().map(|(k, _)| k) {
                Some(PathPickerKind::Pdf { replace }) => {
                    if let Some((library, _)) = &this.pdf_library {
                        let group = modal.read(cx).pdf_group;
                        library.update(cx, |library, cx| {
                            library.import_file(path, *replace, group, cx)
                        });
                    }
                    this.path_picker = None;
                    this._path_picker_subs.clear();
                }
                Some(PathPickerKind::DataFile) => {
                    this.state.data_file = path;
                    this.path_picker = None;
                    this._path_picker_subs.clear();
                    this.do_import_data(cx);
                }
                Some(PathPickerKind::SchemaDir) => {
                    this.path_picker = None;
                    this._path_picker_subs.clear();
                    this.review_import(path, return_focus.clone(), cx);
                }
                Some(kind @ (PathPickerKind::ExportDir | PathPickerKind::WorldExportDir)) => {
                    let handoff = matches!(kind, PathPickerKind::WorldExportDir);
                    this.path_picker = None;
                    this._path_picker_subs.clear();
                    this.do_run_export(path, handoff, cx);
                }
                None => {}
            }
            cx.notify();
        });

        let cancel_sub = cx.subscribe(&modal, |this, _modal, _: &PathCancelled, cx| {
            this.path_picker = None;
            this._path_picker_subs.clear();
            cx.notify();
        });

        self.path_picker = Some((kind, modal));
        self._path_picker_subs = vec![confirm_sub, cancel_sub, previous_sub];
        cx.notify();
    }

    pub(crate) fn do_save_active(&mut self, cx: &mut Context<Self>) {
        self.do_save_editor(false, cx);
    }

    pub(crate) fn do_save_all(&mut self, cx: &mut Context<Self>) {
        self.do_save_editor(true, cx);
    }

    fn do_save_editor(&mut self, all: bool, cx: &mut Context<Self>) {
        // Save All is also the explicit full workspace flush.
        if all {
            self.graph_canvas.read(cx).save_layout();
        }

        let result = self.node_editor.update(cx, |editor, cx| {
            if all {
                editor.save_dirty_tabs(cx)
            } else {
                editor.save_active_tab(cx)
            }
        });
        self.finish_editor_save(result, cx);
    }

    fn save_and_close_editor_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        let result = self
            .node_editor
            .update(cx, |editor, cx| editor.save_and_close_tab(index, cx));
        self.finish_editor_save(result, cx);
    }

    fn finish_editor_save(&mut self, mut result: EditorSaveResult, cx: &mut Context<Self>) {
        if !result.group_assignments.is_empty()
            && !self.node_panel.update(cx, |panel, cx| {
                panel.assign_saved_groups(&result.group_assignments, cx)
            })
        {
            result.group_save_error = Some("Could not save group membership");
        }
        if let Some(diagnostic) = result.user_diagnostic() {
            self.state.data_status = Some(diagnostic);
        }

        // A clean-tab Save also retries a previous indexing failure. Never
        // reapply the edit just to make it searchable.
        if !result.saved_ids.is_empty()
            || (!result.has_failures() && self.state.graph.search_pending().unwrap_or(false))
        {
            self.publish_saved_search(cx);
        }
        if result.has_failures() {
            self.failed_editor_save = Some(result);
        } else if !result.saved_ids.is_empty() {
            self.failed_editor_save = None;
        }
        cx.notify();
    }

    /// The graph, not the set of open tabs, knows which documents changed.
    /// Never propagate an indexing failure as an edit failure.
    fn publish_saved_search(&mut self, cx: &mut Context<Self>) {
        if let Some((token, _task)) = self.projection_task.take() {
            token.supersede();
        }
        match self.state.graph.refresh_search_after_save() {
            Ok(Some(ids)) => {
                self.keyword_status = Some(KeywordStatus::Current);
                self.state.embedding_plan.enqueue_rechunks(ids);
                self.run_embedding_plan(true, cx);
                return;
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, "Retrying keyword indexing after commit"),
        }
        self.keyword_status = Some(KeywordStatus::Indexing);
        let graph = self.state.graph.clone();
        let token = CancellationToken::new();
        let worker = token.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    graph.refresh_search(&worker)?;
                    graph.search_pending()
                })
                .await;
            this.update(cx, |view, cx| {
                if matches!(result, Ok(false)) {
                    view.keyword_status = Some(KeywordStatus::Current);
                    view.run_embedding_plan(true, cx);
                } else {
                    if let Err(error) = result {
                        tracing::warn!(%error, "Keyword indexing remains pending");
                    }
                    view.keyword_status = Some(KeywordStatus::Retry);
                }
                cx.notify();
            })
            .ok();
        });
        self.projection_task = Some((token, task));
    }

    // ── Node create / delete (driven by node panel events) ────────────────

    /// Create an in-memory Details draft. Storage is not touched until Save.
    fn create_node(&mut self, request: &CreateNodeRequest, cx: &mut Context<Self>) {
        let meta = ObjectMetadata::new(request.object_type.clone(), String::new());
        self.node_editor.update(cx, |editor, cx| {
            editor.open_new_draft(meta, request.group.clone(), cx)
        });
        self.dock_state.activate_panel(PanelId::World);
        self.dock_state.activate_panel(PanelId::Details);
        self.schedule_workspace_persist(cx);
        cx.notify();
    }

    /// Delete a node by its `ObjectId`, close any open editor tab for it,
    /// and refresh the snapshot.
    fn delete_node_by_id(&mut self, node_id: ObjectId, cx: &mut Context<Self>) {
        // Delete from DB (cascades to edges, chunks, etc.).
        match self.state.graph.delete_object(node_id) {
            Ok(()) => {
                // Mutate dependent UI state only after the database commit succeeds.
                self.node_editor.update(cx, |editor, cx| {
                    if let Some(idx) = editor.tabs.iter().position(|t| t.node_id == node_id) {
                        editor.close_tab(idx, cx);
                    }
                    editor.remove_stale_edge_refs(node_id, cx);
                    cx.notify();
                });
                if self.selection.read(cx).selected_node_id == Some(node_id) {
                    self.selection
                        .update(cx, |selection, cx| selection.clear(cx));
                }
                self.publish_saved_search(cx);
            }
            Err(e) => {
                self.state.data_status = Some(format!("Delete failed: {e}"));
            }
        }
        cx.notify();
    }

    /// Format the `embedding_status` string from a completed [`EmbeddingOutcome`].
    /// Returns `None` when nothing was actually embedded (total == 0).
    fn format_embedding_outcome(outcome: &EmbeddingOutcome) -> Option<String> {
        if outcome.deferred {
            return Some(
                "Semantic indexing paused. It will retry on the next model activation.".into(),
            );
        }
        if outcome.stored == 0 && outcome.skipped == 0 {
            return (outcome.hq_stored > 0)
                .then(|| format!("Indexed {} HQ chunk(s)", outcome.hq_stored));
        }
        let hq_suffix = if outcome.hq_stored > 0 {
            format!(" (+{} HQ)", outcome.hq_stored)
        } else {
            String::new()
        };
        if outcome.skipped > 0 {
            Some(format!(
                "Embedded {}{hq_suffix} chunk(s), {} failed",
                outcome.stored, outcome.skipped
            ))
        } else {
            Some(format!("Embedded {}{hq_suffix} chunk(s)", outcome.stored))
        }
    }

    /// Run pending rechunks and, if requested, a bulk backfill. Supersession
    /// fences old writes but keeps uncommitted rechunk IDs for the successor.
    fn run_embedding_plan(&mut self, sweep_requested: bool, cx: &mut Context<Self>) {
        if !self.check_demand(Some(sweep_requested), cx) {
            self.dispatch_embedding_plan(sweep_requested, cx);
        }
    }

    fn dispatch_embedding_plan(&mut self, sweep_requested: bool, cx: &mut Context<Self>) {
        if self.profile_pending {
            return; // Edits stay in the authority for the successor.
        }
        let queue = match self.state.inference_queue.clone() {
            Some(q) => q,
            None => {
                tracing::info!(
                    ui_action = "embedding",
                    phase = "skipped_no_queue",
                    "UI action skipped"
                );
                return;
            }
        };
        let hq_queue = self.state.hq_queue.clone();
        if !queue.has_embedding() && !hq_queue.as_ref().is_some_and(|q| q.has_embedding()) {
            tracing::info!(
                ui_action = "embedding",
                phase = "skipped_no_provider",
                "UI action skipped"
            );
            return;
        }
        let graph = self.state.graph.clone();
        let tokio_rt = self.state.tokio_rt.clone();
        if queue.embedding_space().is_none() {
            self.state.embedding_status = Some(
                "Semantic indexing requires a verified standard model. Select a compatible embedding profile or use keyword search.".into()
            );
            cx.notify();
            return;
        }
        let rebuild = match state::needs_rebuild(&graph, &queue, hq_queue.as_ref()) {
            Ok(rebuild) => rebuild,
            Err(error) => {
                self.state.embedding_status =
                    Some(format!("Semantic indexing unavailable: {error}"));
                cx.notify();
                return;
            }
        };

        let sweep = if rebuild {
            true
        } else if sweep_requested {
            match EmbeddingPlan::embed_all().has_pending_work(
                &graph,
                queue.has_embedding(),
                hq_queue.as_ref().is_some_and(|q| q.has_embedding()),
            ) {
                Ok(pending) => pending,
                Err(e) => {
                    self.state.embedding_status = Some(format!("Embedding check failed: {e}"));
                    cx.notify();
                    return;
                }
            }
        } else {
            false
        };
        if !sweep && !self.state.embedding_plan.has_waiting_rechunks() {
            if !self.state.embedding_plan.is_active() {
                self.state.embedding_status = None;
                cx.notify();
            }
            return;
        }

        let started = self.state.embedding_plan.start_plan(rebuild);
        let generation = started.generation;
        let superseded = started.superseded;
        let count = started.rechunk_count();
        let (plan_kind, label) = match (count, sweep) {
            _ if rebuild => (
                "rebuild",
                "Rebuilding semantic index for the selected model…".to_owned(),
            ),
            (0, _) => ("embed_all", EmbeddingPlan::embed_all().label()),
            (_, false) => ("rechunk", format!("Re-embedding {count} node(s)…")),
            (_, true) => (
                "rechunk_and_embed_all",
                format!("Re-embedding {count} node(s)…"),
            ),
        };
        self.state.embedding_status = Some(if superseded {
            format!("{label} (previous work cancelled)")
        } else {
            label
        });
        if superseded {
            tracing::info!(
                ui_action = "embedding",
                phase = "superseded",
                plan_kind,
                "Previous embedding work was cancelled and may no longer update UI status"
            );
        }
        cx.notify();

        // Shared progress state written by the tokio worker, read by the poller.
        let progress_state: Arc<parking_lot::Mutex<Option<EmbeddingProgress>>> =
            Arc::new(parking_lot::Mutex::new(None));
        let progress_write = Arc::clone(&progress_state);

        // Poller: reads shared progress every 500 ms and refreshes the status bar.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(500))
                    .await;
                let snap = progress_state.lock().clone();
                let keep_running = this
                    .update(cx, |view: &mut AppView, cx| {
                        if !view.state.embedding_plan.is_current(generation) {
                            return false;
                        }
                        if let Some(EmbeddingProgress::Rechunking { done, total, .. }) = snap {
                            view.state.embedding_status =
                                Some(format!("Re-embedding… ({done}/{total})"));
                            cx.notify();
                        }
                        true
                    })
                    .ok();
                if keep_running != Some(true) {
                    return;
                }
            }
        })
        .detach();

        // Worker: runs the plan on the tokio runtime and reports its outcome only
        // while its generation remains authoritative for UI state.
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(
                    async move {
                        let embedding_start = std::time::Instant::now();
                        tracing::info!(
                            ui_action = "embedding",
                            phase = "started",
                            plan_kind,
                            "UI action started"
                        );
                        let outcome = tokio_rt.block_on(async move {
                            started
                                .execute(&graph, &queue, hq_queue.as_ref(), sweep, move |p| {
                                    *progress_write.lock() = Some(p);
                                })
                                .await
                        });
                        tracing::info!(
                            ui_action = "embedding",
                            phase = "finished",
                            plan_kind,
                            duration_ms = embedding_start.elapsed().as_millis() as u64,
                            stored = outcome.stored,
                            skipped = outcome.skipped,
                            hq_stored = outcome.hq_stored,
                            "UI action finished"
                        );
                        outcome
                    }
                    .instrument(tracing::info_span!("embedding_plan", plan_kind)),
                )
                .await;

            this.update(cx, |view: &mut AppView, cx| {
                if !view.state.embedding_plan.finish(generation) {
                    return;
                }
                if view.profile_pending {
                    view.state.embedding_status = None;
                    view.advance_live_profile(cx);
                } else {
                    view.state.embedding_status = Self::format_embedding_outcome(&outcome);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn do_export_picker(
        &mut self,
        handoff: bool,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let (kind, title, initial) = if handoff {
            // A handoff is a closed directory. Don't default to the folder
            // containing a manifest from an earlier import or the bundled example.
            (
                PathPickerKind::WorldExportDir,
                "Export Universe",
                std::env::home_dir().unwrap_or_else(|| ".".into()),
            )
        } else {
            (
                PathPickerKind::ExportDir,
                "Export Data",
                self.state
                    .data_file
                    .parent()
                    .unwrap_or_else(|| std::path::Path::new("."))
                    .into(),
            )
        };
        self.open_path_picker(
            kind,
            PickerMode::Directory,
            title,
            &initial.to_string_lossy(),
            window,
            cx,
        );
    }

    fn do_run_export(
        &mut self,
        out_dir: std::path::PathBuf,
        handoff: bool,
        cx: &mut Context<Self>,
    ) {
        let graph = self.state.graph.clone();

        self.state.data_status = Some("Exporting…".to_string());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if handoff {
                        let timestamp = chrono::Utc::now().format("%Y%m%d_%H%M%S_%3f");
                        let out_path = out_dir.join(format!("world_{timestamp}"));
                        let summary = graph.export_desktop_world(&out_path, &CancellationToken::new())?;
                        return Ok((out_path, summary.node_count, summary.edge_count));
                    }
                    let timestamp = chrono::Utc::now().format("%Y%m%d_%H%M%S");
                    let out_path = out_dir.join(format!("export_{timestamp}.jsonl"));
                    let (nodes, edges) = u_forge_core::ingest::export_json_data(&graph, &out_path)?;
                    Ok::<_, anyhow::Error>((out_path, nodes, edges))
                })
                .await;

            this.update(cx, |view: &mut AppView, cx| {
                match result {
                    Ok((path, node_count, edge_count)) => {
                        let filename = path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                        view.state.data_status = Some(format!(
                            "Exported {node_count} universe items, {edge_count} relationships → {filename}"
                        ));
                    }
                    Err(e) => {
                        view.state.data_status = Some(format!("Export failed: {e:#}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Drop for AppView {
    fn drop(&mut self) {
        // On Linux the default GPUI quit mode is LastWindowClosed. The root
        // entity can therefore be released as part of closing the final
        // window; do not rely exclusively on its app-quit subscription still
        // being registered at that point.
        self.shutdown_for_exit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_focus_cycle_wraps_in_both_directions() {
        assert_eq!(next_focus_index(None, 4, false), Some(0));
        assert_eq!(next_focus_index(Some(3), 4, false), Some(0));
        assert_eq!(next_focus_index(None, 4, true), Some(3));
        assert_eq!(next_focus_index(Some(0), 4, true), Some(3));
        assert_eq!(next_focus_index(None, 0, false), None);
    }
}
