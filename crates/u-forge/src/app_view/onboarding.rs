use super::*;
use crate::setup_panel::{CacheRequested, CacheTarget, SetupChatTarget};
use u_forge_core::lemonade::{CatalogModel, SetupRole, setup_chat_models};

#[derive(Default)]
pub(super) struct Bootstrap {
    pub(super) standard: Option<String>,
    pub(super) queued: HashSet<String>,
    pub(super) notice: Option<String>,
    pub(super) hq_after_discovery: bool,
    pub(super) hq_changed: bool,
    pub(super) recover_standard_at: Option<u64>,
}

fn by_size(catalog: &LemonadeServerCatalog) -> Vec<&CatalogModel> {
    let mut models = setup_chat_models(catalog);
    models.sort_by(|a, b| {
        let size = |m: &CatalogModel| m.size_gb.unwrap_or(f64::INFINITY);
        size(a).total_cmp(&size(b)).then_with(|| a.id.cmp(&b.id))
    });
    models
}

pub(super) fn needs_starter_defaults(config: &AppConfig) -> bool {
    !config.lemonade.hardware_profile_initialized
        && !config.custom_hardware_profile
        && (config.inactive_backend.is_some() || config.chat.routing_preference.is_none())
        && config.chat.unpinned_auto()
        && config.models.chat_lineup.ids().is_empty()
}

pub(super) fn select_starter_chat(catalog: &LemonadeServerCatalog, config: &mut AppConfig) {
    let candidates = ChatProfiles::provisionable(catalog, config);
    if let Some(model) = by_size(catalog).into_iter().find(|model| {
        // Without size evidence leave Auto intact, not an alphabetical pin.
        model.size_gb.is_some()
            && candidates
                .choices()
                .iter()
                .any(|profile| profile.model == model.id)
    }) {
        config.chat.active_device_config_mut().model = Some(model.id.clone());
    }
}

pub(crate) struct BootstrapStatus {
    pub message: String,
    pub progress: Option<String>,
    pub models: Vec<(String, String)>,
    pub hq: bool,
    pub managed: bool,
    pub additional: Vec<(SetupChatTarget, Option<f64>, bool)>,
}

impl AppView {
    pub(super) fn managed_bootstrap(&self) -> bool {
        self.state
            .lemonade_connection
            .as_ref()
            .is_some_and(|c| c.ownership() == LemonadeOwnership::Embedded)
    }

    pub(crate) fn bootstrap_status(&self, cx: &App) -> BootstrapStatus {
        let config = self.saved_settings();
        let managed = self.managed_bootstrap() && self.chat_catalog().is_some();
        let busy = self.profile_pending
            || matches!(
                self.lemonade_init_state,
                LemonadeInitState::Discovering | LemonadeInitState::CapabilitiesLoading
            );
        let mut details = BootstrapStatus {
            message: if self.uses_cpu_routing() {
                self.cpu_status.clone()
            } else {
                match self.lemonade_init_state {
                    LemonadeInitState::Offline | LemonadeInitState::Failed => {
                        "AI is offline. Connect from Assistant when you’re ready."
                    }
                    LemonadeInitState::Discovering if !managed => {
                        "Checking which AI features are available…"
                    }
                    _ if !managed => {
                        "You’re using an external server. Manage its models in Backend Settings."
                    }
                    _ if self.bootstrap.hq_after_discovery => {
                        "HQ embedding is queued until hardware discovery succeeds."
                    }
                    _ if busy || !self.bootstrap.queued.is_empty() => {
                        "Preparing AI models and backends in the background."
                    }
                    _ if !self.acquisition_issues.is_empty()
                        || self.lemonade_init_state == LemonadeInitState::Degraded =>
                    {
                        "Some AI features are unavailable. Check Backend Settings for details."
                    }
                    _ => "AI setup finished. You can add more models in Backend Settings.",
                }
                .to_string()
            },
            progress: self
                .bootstrap
                .notice
                .clone()
                .or_else(|| self.state.management_status.clone())
                .or_else(|| self.state.embedding_status.clone()),
            models: Vec::new(),
            hq: self.bootstrap.hq_after_discovery || config.embedding.high_quality_embedding,
            managed,
            additional: Vec::new(),
        };
        if managed && let Some(catalog) = self.chat_catalog() {
            let queue = self.state.inference_queue.as_ref();
            let standard = self
                .bootstrap
                .standard
                .as_deref()
                .filter(|_| !self.profile_pending && queue.is_some_and(|q| q.has_embedding()));
            details.models = self
                .setup_panel
                .read(cx)
                .bootstrap_models(busy, standard, |role| {
                    !self.profile_pending
                        && match role {
                            SetupRole::StandardEmbedding | SetupRole::NpuEmbedding => false,
                            SetupRole::Reranking => queue.is_some_and(|q| q.has_reranking()),
                            SetupRole::HighQualityEmbedding => self
                                .state
                                .hq_queue
                                .as_ref()
                                .is_some_and(|q| q.has_embedding()),
                            SetupRole::Chat => self.chat_panel.read(cx).has_provider(),
                        }
                });
            let chat = config.chat.active_device_config().model.as_deref();
            details.additional = by_size(catalog)
                .into_iter()
                .filter(|m| !m.downloaded && Some(m.id.as_str()) != chat)
                .filter_map(|m| {
                    Some((
                        SetupChatTarget::listed(catalog, &m.id).ok()?,
                        m.size_gb,
                        self.bootstrap.queued.contains(&m.id),
                    ))
                })
                .collect();
        }
        details
    }

    pub(crate) fn queue_onboarding_model(
        &mut self,
        model: SetupChatTarget,
        cx: &mut Context<Self>,
    ) {
        if !self.managed_bootstrap()
            || self.chat_catalog().is_none()
            || !self.bootstrap.queued.insert(model.id.clone())
        {
            return;
        }
        self.bootstrap.notice = None;
        // SetupSession serializes these jobs behind the active managed pulls.
        self.cache_model(
            CacheRequested {
                target: CacheTarget::Chat(model),
                retry: false,
                confirmed_external: false,
            },
            cx,
        );
        cx.notify();
    }

    pub(crate) fn set_onboarding_hq(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if !self.managed_bootstrap() {
            return;
        }
        // Partial discovery has neither a starter nor a reliable HQ device.
        // Don't turn the factory profile into a custom one by saving it here.
        if self.saved_config.is_none() && needs_starter_defaults(&self.state.app_config) {
            self.bootstrap.hq_after_discovery = enabled;
            if enabled {
                self.do_init_lemonade(cx);
            }
            cx.notify();
            return;
        }
        let mut config = self.saved_settings().clone();
        if enabled {
            enable_hq_device(&mut config, self.chat_catalog());
        }
        config.embedding.high_quality_embedding = enabled;
        if let Err(error) = self.saved_settings().persist_settings(&config) {
            self.bootstrap.notice = Some(format!("Could not save HQ embedding: {error}"));
        } else {
            self.bootstrap.notice = None;
            self.setup_panel.update(cx, |panel, cx| {
                panel.set_profile(config.clone());
                cx.notify();
            });
            self.saved_config = Some(config);
            self.bootstrap.hq_changed = true;
            // Do not cancel the starter downloads to change an optional lane.
            if self.profile_pending
                || self.lemonade_init_state != LemonadeInitState::CapabilitiesLoading
            {
                self.apply_queued_hq(cx);
            }
        }
        cx.notify();
    }

    pub(super) fn start_world(&mut self, action: StartWorld, cx: &mut Context<Self>) {
        self.restore_docks(cx);
        self.active_world_canvas_view = WorldCanvasViewId::Connections;
        self.dock_state.activate_panel(PanelId::World);
        let selected = match action {
            StartWorld::Location(ty) => {
                let node = ObjectMetadata::new(ty.into(), roll_location());
                self.dock_state.activate_panel(PanelId::Details);
                // Normal Details validation and save: if an imported schema needs
                // more fields, keep the named draft open with its diagnostic.
                let result = self.node_editor.update(cx, |editor, cx| {
                    editor.open_new_draft(node, None, cx);
                    editor.save_active_tab(cx)
                });
                let saved = result.saved_ids.first().copied();
                self.finish_editor_save(result, cx);
                saved
            }
            StartWorld::Explore => match most_connected(&self.state.graph) {
                Ok(id) => id,
                Err(error) => {
                    self.state.data_status =
                        Some(format!("Could not select a starting item: {error}"));
                    None
                }
            },
            StartWorld::Open => None,
        };
        if let Some(id) = selected {
            self.selection
                .update(cx, |selection, cx| selection.select_by_id(Some(id), cx));
        }
        self.refresh_native_menus(cx);
        self.schedule_workspace_persist(cx);
        cx.notify();
    }
}

// Read the committed graph, not a canvas snapshot that may still be rebuilding.
fn most_connected(graph: &KnowledgeGraph) -> anyhow::Result<Option<ObjectId>> {
    let mut degree = HashMap::<ObjectId, usize>::new();
    for edge in graph.get_all_edges()? {
        *degree.entry(edge.from).or_default() += 1;
        if edge.to != edge.from {
            *degree.entry(edge.to).or_default() += 1;
        }
    }
    if let Some((id, _)) = degree.into_iter().max_by_key(|(_, count)| *count) {
        return Ok(Some(id));
    }
    Ok(graph.get_all_objects()?.first().map(|node| node.id))
}

fn roll_location() -> String {
    const ROOTS: [&str; 16] = [
        "Alder", "Ash", "Birch", "Briar", "Cinder", "Copper", "Dawn", "Elm", "Frost", "Grey",
        "Mist", "Oak", "Reed", "Silver", "Stone", "Willow",
    ];
    const ENDS: [&str; 16] = [
        "bank", "bridge", "brook", "cliff", "cross", "dale", "fall", "ford", "gate", "haven",
        "hill", "mere", "port", "reach", "vale", "watch",
    ];
    let roll = uuid::Uuid::new_v4().as_bytes()[0] as usize;
    format!("{}{}", ROOTS[roll >> 4], ENDS[roll & 15])
}
