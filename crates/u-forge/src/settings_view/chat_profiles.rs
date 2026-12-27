//! Ordinary chat preferences. Only the existing Settings save can publish a draft.

use super::*;
mod inventory;
use crate::setup_panel::SetupChatTarget;
use u_forge_core::config::{BackendChat, BackendProfiles};
use u_forge_core::{
    ChatConfig,
    lemonade::{
        LemonadeServerCatalog,
        catalog::RemoteRoute,
        chat_selection::{ChatProfile, ChatProfiles},
        topology::InventoryStatus,
    },
    routing_policy::ManualRoutingPreference::{self, Performance, PowerSaver},
};

// The model pin is the only part of a device slot used for routing. Keep
// it intact when comparing route intent or publishing local request options.
pub(crate) fn copy_device_request_options(to: &mut ChatDeviceConfig, from: &ChatDeviceConfig) {
    let model = to.model.take();
    to.clone_from(from);
    to.model = model;
}

pub(crate) fn copy_chat_request_options(to: &mut ChatConfig, from: &ChatConfig) {
    to.sampling.clone_from(&from.sampling);
    copy_device_request_options(&mut to.gpu, &from.gpu);
    copy_device_request_options(&mut to.npu, &from.npu);
    copy_device_request_options(&mut to.cpu, &from.cpu);
}

pub(crate) fn copy_backend_chat_request_options(to: &mut BackendChat, from: &BackendChat) {
    copy_device_request_options(&mut to.gpu, &from.gpu);
    copy_device_request_options(&mut to.npu, &from.npu);
    copy_device_request_options(&mut to.cpu, &from.cpu);
}

pub(crate) struct RefreshChatProfiles;
impl EventEmitter<RefreshChatProfiles> for SettingsView {}

pub(super) struct Chooser {
    pub(super) backend_menu: Option<crate::ui::popup::Popup>,
    saved: ChatConfig,
    pub(super) advanced_details: bool,
    session_mode: Option<ManualRoutingPreference>,

    pub(super) active_sampling: Option<super::sampling::Combination>,
    pub(super) edit_sampling: Option<super::sampling::Combination>,
    session_name: Option<String>,
    session_route: Option<String>,
    session_details: Option<String>,
    live_pending: bool,
    pub(super) catalog: Option<LemonadeServerCatalog>,
    profiles: ChatProfiles,
    menu_profiles: ChatProfiles,
    refreshing: bool,
    baseline: BackendProfiles,
    restored: Vec<ManualRoutingPreference>,
    inventories: [inventory::Inventory; 4],
    remote_applied: Vec<(ManualRoutingPreference, RemoteRoute)>,
}

impl Chooser {
    pub(super) fn new(config: &AppConfig, cx: &mut Context<SettingsView>) -> Self {
        Self {
            backend_menu: None,
            saved: config.chat.clone(),
            advanced_details: false,
            session_mode: config.chat.routing_preference,

            active_sampling: None,
            edit_sampling: None,
            session_name: None,
            session_route: None,
            session_details: None,
            live_pending: false,
            catalog: None,
            profiles: ChatProfiles::default(),
            menu_profiles: ChatProfiles::default(),
            refreshing: false,
            remote_applied: vec![],
            inventories: [
                SetupRole::Chat,
                SetupRole::StandardEmbedding,
                SetupRole::HighQualityEmbedding,
                SetupRole::Reranking,
            ]
            .map(|role| inventory::Inventory::new(role, cx)),
            baseline: config.backend_profiles(),
            restored: Vec::new(),
        }
    }

    pub(super) fn mark_saved(&mut self, config: &AppConfig) {
        self.saved = config.chat.clone();
        self.baseline = config.backend_profiles();
        self.restored.clear();
        self.remote_applied.clear();
    }

    fn matches_saved(&self, chat: &ChatConfig) -> bool {
        self.saved.logical_model == chat.logical_model
            && self.saved.local_models_only == chat.local_models_only
            && self.saved.remote_chat == chat.remote_chat
            && self.saved.routing_preference == chat.routing_preference
            && self.saved.preferred_device == chat.preferred_device
            && self.saved.gpu.model == chat.gpu.model
            && self.saved.npu.model == chat.npu.model
            && self.saved.cpu.model == chat.cpu.model
    }
}

fn pending_artifact(catalog: &LemonadeServerCatalog, registration: &str) -> Option<String> {
    let row = catalog
        .models
        .iter()
        .find(|m| m.id == registration && !m.downloaded)?;
    let target = SetupChatTarget::capture(catalog, &row.id).ok()?;
    let action = if catalog.topology().ownership()
        == Some(u_forge_core::lemonade::LemonadeOwnership::Embedded)
    {
        "Managed acquisition may download"
    } else {
        "External download requires confirmation"
    };
    Some(format!("{action}: {}", target.description()))
}

fn mode_name(mode: Option<ManualRoutingPreference>) -> &'static str {
    mode.unwrap_or(Performance).label()
}

impl SettingsView {
    pub(crate) fn track_chat_session(
        &mut self,
        panel: &gpui::Entity<crate::chat_panel::ChatPanel>,
        launch: &ChatConfig,
        cx: &mut Context<Self>,
    ) {
        self.chooser.session_mode = launch.routing_preference;

        self.chooser.active_sampling = panel.read(cx).active_sampling();
        self.chooser.session_name = panel.read(cx).selected_chat_name();
        self.chooser.session_route = panel.read(cx).selected_chat_route();
        self.chooser.session_details = panel.read(cx).selected_chat_details();
        self._subscriptions
            .push(cx.observe(panel, |view, panel, cx| {
                let name = panel.read(cx).selected_chat_name();
                let route = panel.read(cx).selected_chat_route();
                let details = panel.read(cx).selected_chat_details();
                let sampling = panel.read(cx).active_sampling();
                if sampling != view.chooser.active_sampling
                    || name != view.chooser.session_name
                    || route != view.chooser.session_route
                    || details != view.chooser.session_details
                {
                    view.chooser.active_sampling = sampling;
                    view.chooser.session_name = name;
                    view.chooser.session_details = details;
                    view.chooser.session_route = route;
                    cx.notify();
                }
            }));
    }

    pub(crate) fn show_live_profile(
        &mut self,
        effective: &ChatConfig,
        pending: bool,
        cx: &mut Context<Self>,
    ) {
        self.chooser.session_mode = effective.routing_preference;
        self.chooser.live_pending = pending;
        cx.notify();
    }

    // Rediscovery can initialize hardware defaults after Save. Apply only
    // those defaults; leave conflicting drafts for the normal Save guard.
    pub(crate) fn sync_hardware_profile(
        &mut self,
        chat: &ChatConfig,
        catalog: &LemonadeServerCatalog,
        cx: &mut Context<Self>,
    ) {
        if !self.dirty
            && self.chooser.matches_saved(chat)
            && self.draft.initialize_hardware_profile(catalog)
        {
            self.rebuild_chat_choices();
            self.project_profile(cx);
            cx.notify();
        }
    }

    // Rows are a projection of the last observation, not a lease on its
    // devices. Recheck on interaction, never in render or on a retry timer.
    pub(crate) fn recheck_expired_catalog(&mut self, cx: &mut Context<Self>) {
        if self
            .chooser
            .catalog
            .as_ref()
            .is_some_and(|catalog| catalog.topology_observation.is_stale())
        {
            self.request_catalog_refresh(cx);
        }
    }

    pub(crate) fn recheck_route_draft_catalog(&mut self, cx: &mut Context<Self>) {
        if !self.request_only_backend_edit() {
            self.recheck_expired_catalog(cx);
        }
    }

    fn request_catalog_refresh(&mut self, cx: &mut Context<Self>) {
        if !self.chooser.refreshing {
            self.status = None;
            self.chooser.refreshing = true;
            // Keep the last inventory painted while the read is in flight.
            // Preview and Save still require a completed, fresh observation.
            cx.emit(RefreshChatProfiles);
            cx.notify();
        }
    }

    pub(crate) fn sync_chat_catalog(
        &mut self,
        catalog: Option<&LemonadeServerCatalog>,
        cx: &mut Context<Self>,
    ) {
        // A pending refresh owns its own completion and error state.
        if !self.chooser.refreshing {
            self.set_chat_catalog(catalog.cloned(), cx);
        }
    }

    pub(crate) fn set_chat_catalog(
        &mut self,
        catalog: Option<LemonadeServerCatalog>,
        cx: &mut Context<Self>,
    ) {
        if let (Some(service), Some(catalog)) = (&self.service, &catalog) {
            service.update(cx, |state, _| state.refresh_catalog(catalog));
        }
        self.chooser.catalog = catalog;
        self.rebuild_chat_choices();
        self.chooser.refreshing = false;
        cx.notify();
    }

    pub(super) fn request_only_backend_edit(&self) -> bool {
        let draft = self.draft.backend_profiles();
        let mut baseline = self.chooser.baseline.clone();
        if draft == baseline {
            return false;
        }
        baseline.sampling.clone_from(&draft.sampling);
        for mode in [Performance, PowerSaver] {
            copy_backend_chat_request_options(
                &mut baseline.get_mut(mode).chat,
                &draft.get(mode).chat,
            );
        }
        baseline == draft
    }

    pub(crate) fn validate_chat_profiles(
        &self,
        current: &AppConfig,
        catalog: Option<&LemonadeServerCatalog>,
        switch: bool,
    ) -> Result<Option<&LemonadeServerCatalog>, &'static str> {
        self.validate_profile_change(current, catalog, switch)?;
        Ok(self.chooser.catalog.as_ref())
    }

    pub(crate) fn validate_setup_draft(
        &self,
        current: &AppConfig,
        catalog: &LemonadeServerCatalog,
    ) -> Result<(), &'static str> {
        // Setup separately checks its selected download, which need not be runnable yet.
        self.validate_profile_change(current, Some(catalog), false)
    }

    fn validate_profile_change(
        &self,
        current: &AppConfig,
        catalog: Option<&LemonadeServerCatalog>,
        switch: bool,
    ) -> Result<(), &'static str> {
        if !self.chooser.matches_saved(&current.chat)
            || self.draft.lemonade.hardware_profile_initialized
                != current.lemonade.hardware_profile_initialized
        {
            return Err(
                "The profile changed outside Settings. Discard this draft and reopen Settings.",
            );
        }
        if !switch && self.request_only_backend_edit() {
            return Ok(()); // No choice to revalidate; persistence still checks the saved baseline.
        }
        let stale = "Model choices changed or expired. Recheck and select again.";
        let pair = self.draft.backend_profiles();
        // A new choice must still be listed by this service. An unchanged
        // pin or a reordered favorite, by contrast, can be retained offline.
        use u_forge_core::lemonade::Capability::{Embedding, Reranking, TextGeneration};
        let saved = &self.chooser.baseline.logical;
        let proposed = &pair.logical;
        let changed = [
            (Embedding, &proposed.standard, &saved.standard),
            (Embedding, &proposed.high_quality, &saved.high_quality),
            (Reranking, &proposed.reranking, &saved.reranking),
        ];
        let mut additions: Vec<_> = changed
            .into_iter()
            .filter(|(_, id, prior)| id != prior)
            .filter_map(|(cap, id, _)| id.clone().map(|id| (cap, id)))
            .collect();
        let mut overrides = Vec::new();
        for mode in [Performance, PowerSaver] {
            let old = self.chooser.baseline.picker(mode);
            let new = pair.picker(mode);
            // A factory tier may not be advertised on this machine. Restoring
            // it doesn't assert availability; ordinary additions still recheck.
            let factory = if self.chooser.restored.contains(&mode) {
                u_forge_core::config::ChatPicker::factory(mode)
            } else {
                Default::default()
            };
            if new.chat != old.chat
                && let Some(id) = new.chat
            {
                additions.push((TextGeneration, id));
            }
            additions.extend(
                new.lineup
                    .into_iter()
                    .filter(|id| !old.lineup.contains(id) && !factory.lineup.contains(id))
                    .map(|id| (TextGeneration, id)),
            );
            for (id, backend) in new.backends {
                if old.backends.get(&id) != Some(&backend)
                    && factory.backends.get(&id) != Some(&backend)
                {
                    overrides.push((mode, id, backend));
                }
            }
        }
        let new_choice = !additions.is_empty() || !overrides.is_empty();
        // Auto and previously saved overrides can be edited offline. If an
        // online preview went stale during a switch, request a fresh preview.
        let preview = switch && (self.chooser.catalog.is_some() || self.chooser.refreshing);
        if new_choice || preview || !self.chooser.remote_applied.is_empty() {
            let catalog = catalog.ok_or(stale)?;
            if self.chooser.refreshing
                || additions
                    .into_iter()
                    .any(|(cap, id)| catalog.logical_model(cap, id.as_str()).is_none())
                || catalog.topology().inventory_status() == InventoryStatus::Stale
                || !self
                    .chooser
                    .catalog
                    .as_ref()
                    .is_some_and(|c| c.base_url == catalog.base_url)
            {
                return Err(stale);
            }
            for (mode, id, backend) in overrides {
                let mut projected = pair.clone();
                projected.active = mode;
                let routes = ChatProfiles::provisionable(catalog, &projected.project(&self.draft));
                if !Self::backend_options(&routes, mode, &id).contains(&backend) {
                    return Err(stale);
                }
            }
            if self
                .chooser
                .remote_applied
                .iter()
                .any(|(_, r)| !catalog.remote_chats.contains(r))
            {
                return Err(stale);
            }
            if preview
                && self
                    .chooser
                    .catalog
                    .as_ref()
                    .and_then(|c| c.remote_route(&self.draft.chat))
                    != catalog.remote_route(&self.draft.chat)
            {
                return Err(stale);
            }
            if preview
                && ChatProfiles::from_catalog(catalog, &self.draft).preview(&self.draft.chat)
                    != self.chooser.profiles.preview(&self.draft.chat)
            {
                return Err(stale);
            }
        }
        Ok(())
    }

    pub(super) fn rebuild_chat_choices(&mut self) {
        let chooser = &mut self.chooser;
        // Menu contents are a display projection, not permission to Save.
        // Preserve them across idle expiry while the interaction rechecks.
        if let Some(catalog) = &chooser.catalog {
            if !catalog.topology_observation.is_stale() {
                chooser.menu_profiles = ChatProfiles::provisionable(catalog, &self.draft);
            }
        } else {
            chooser.menu_profiles = ChatProfiles::default();
        }
        chooser.profiles = chooser
            .catalog
            .as_ref()
            .map(|c| ChatProfiles::from_catalog(c, &self.draft))
            .unwrap_or_default();
    }

    // Edit the same per-registration load options used by resolution. Keep
    // overrides reachable even when the edit changes which model Auto picks.
    pub(super) fn assistant_context(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use u_forge_core::lemonade::ASSISTANT_MIN_CONTEXT;
        let mut section = div().flex().flex_col().gap_2();
        let Some(catalog) = &self.chooser.catalog else {
            return section;
        };
        let chat = &self.draft.chat;
        // A managed preview may target a pending installation. Also offer
        // the registration that can actually serve the draft right now.
        let preview = self.chooser.profiles.preview(chat).profile;
        let runnable = self.chooser.profiles.resolve(chat.mode(), chat).profile;
        for model in &catalog.models {
            let id = &model.id;
            let context = self
                .draft
                .models
                .load_params
                .get(id)
                .and_then(|p| p.ctx_size);
            if !model.supports_chat_download()
                || !model.supports_tool_calling()
                || (context.is_none()
                    && preview.is_none_or(|p| p.model != *id)
                    && runnable.is_none_or(|p| p.model != *id))
            {
                continue;
            }
            let maximum = model.max_context_window.filter(|&n| n > 0);
            let mut row = div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(format!("Context · {id}"));
            // Include nonstandard model limits and hand-edited values.
            let sizes = [4096, 8192, 16_384, 32_768, ASSISTANT_MIN_CONTEXT, 131_072]
                .into_iter()
                .filter(|&tokens| maximum.is_none_or(|max| tokens <= max))
                .map(Some)
                .chain([maximum, context, None])
                .collect::<std::collections::BTreeSet<_>>();
            for size in sizes {
                let label = size.map_or_else(|| "Auto".into(), |n| n.to_string());
                let key = format!("settings-context-{id}-{label}");
                let model = id.clone();
                row = row.child(
                    div().debug_selector(move || key.clone()).child(
                        gpui::component::radio::Radio::new(format!("context-{id}-{label}"))
                            .accessibility_label(format!("{id} context: {label}"))
                            .label(label)
                            .checked(context == size)
                            .on_change(cx.listener(move |view, _, _, cx| {
                                let loads = &mut view.draft.models.load_params;
                                let options = loads.entry(model.clone()).or_default();
                                options.ctx_size = size;
                                if *options == Default::default() {
                                    loads.remove(&model);
                                }
                                view.rebuild_chat_choices();
                                view.mark_dirty(cx);
                            })),
                    ),
                );
            }
            section = section.child(row);
            if model.recipe == "loom" {
                section = section.child(
                    "Loom has a fixed window. An explicit size limits the Assistant budget only.",
                );
            }
            if context.is_some_and(|n| n < ASSISTANT_MIN_CONTEXT) {
                section = section.child("Below 65,536 tokens: long requests and tool results may not fit. Tool Mode uses the least context.");
            } else if context.is_none() && model.recipe != "loom" {
                section = section.child("Auto keeps larger windows and requests at least 65,536 tokens for the Assistant.");
            }
        }
        section
    }

    fn remote_pin_status(&self) -> &'static str {
        let chat = &self.draft.chat;
        if chat.local_models_only {
            return "Disabled by Local models only";
        }
        if self.chooser.refreshing {
            return "Checking…";
        }
        let Some(catalog) = &self.chooser.catalog else {
            return "Not verified";
        };
        if catalog.diagnostics.system_info.is_some()
            || catalog.topology().inventory_status() == InventoryStatus::Stale
        {
            "Not verified"
        } else if catalog.remote_route(chat).is_none() {
            "Unavailable — refresh or replace"
        } else {
            "Remote"
        }
    }

    fn chat_choices(&self) -> Option<&ChatProfiles> {
        let catalog = self.chooser.catalog.as_ref()?;
        (!self.chooser.refreshing
            && catalog.topology().inventory_status() == InventoryStatus::Reported
            && catalog.diagnostics.system_info.is_none()
            && !catalog.backends.is_empty())
        .then_some(&self.chooser.profiles)
    }

    pub(crate) fn profile_backend_label(profile: &ChatProfile) -> &str {
        u_forge_core::config::ChatBackend::from_route(profile.recipe(), profile.backend())
            .map_or(profile.backend(), |backend| {
                Self::chat_backend_label(Some(backend))
            })
    }

    fn preview_name<'a>(&'a self, profile: &'a ChatProfile) -> &'a str {
        self.chooser
            .catalog
            .as_ref()
            .and_then(|catalog| {
                catalog.logical_model(
                    u_forge_core::lemonade::Capability::TextGeneration,
                    profile.logical.as_str(),
                )
            })
            .map_or(&profile.model, |model| model.display_name)
    }

    pub(super) fn chat_profile_section(
        &self,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let chat = &self.draft.chat;
        let refresh = Button::new("refresh-chat-profiles")
            .small()
            .label(if self.chooser.refreshing {
                "Refreshing…"
            } else {
                "Refresh"
            })
            .disabled(self.chooser.refreshing)
            .tooltip("Update inventory and Preview without switching the current Session")
            .on_click(cx.listener(|view, _, _, cx| view.request_catalog_refresh(cx)));
        let policy_buttons = [
            ("policy-performance", Performance),
            ("policy-saver", PowerSaver),
        ]
        .into_iter()
        .map(|(id, mode)| {
            div().debug_selector(move || id.into()).child(
                // A selected button can still be activated to migrate a flat
                // configuration explicitly. A checked radio suppresses that click.
                power_button(id, mode, chat.mode() == mode, cx)
                    .small()
                    .label(mode.label())
                    .tooltip(power_help(mode))
                    .aria_selected(chat.mode() == mode)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if view.draft.chat.routing_preference != Some(mode) {
                            view.switch_profile(mode, cx);
                        }
                    })),
            )
        })
        .collect::<Vec<_>>();
        let mut section = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(theme.metrics.space_2))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        Label::new("Power profile")
                            .text_size(theme.typography.body)
                            .font_semibold(),
                    )
                    .children(policy_buttons)
                    .child(
                        div()
                            .ml_auto()
                            .debug_selector(|| "refresh-chat-profiles".into())
                            .child(refresh),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(format!(
                        "Session: {} · {}",
                        mode_name(self.chooser.session_mode),
                        self.chooser
                            .session_name
                            .as_deref()
                            .unwrap_or("No chat selected"),
                    ))
                    .when(
                        self.chooser.live_pending
                            || chat.mode() != self.chooser.saved.mode()
                            || self.chooser.session_mode.unwrap_or(Performance)
                                != self.chooser.saved.mode(),
                        |row| {
                            let suffix = if self.chooser.live_pending {
                                " (pending)"
                            } else {
                                ""
                            };
                            row.child(format!(
                                "Saved: {}{suffix}",
                                self.chooser.saved.mode().label()
                            ))
                        },
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child("GPU runtime")
                    .children(
                        [
                            ("runtime-vendor", GpuRuntimePreference::Vendor),
                            ("runtime-vulkan", GpuRuntimePreference::Vulkan),
                        ]
                        .into_iter()
                        .map(|(id, runtime)| {
                            div().debug_selector(move || id.into()).child(
                                gpui::component::radio::Radio::new(id)
                                    .label(format!("{runtime:?}"))
                                    .accessibility_label(format!("GPU runtime: {runtime:?}"))
                                    .checked(self.draft.models.default_gpu_runtime == runtime)
                                    .on_change(cx.listener(move |view, _, _, cx| {
                                        view.draft.models.default_gpu_runtime = runtime;
                                        view.rebuild_chat_choices();
                                        view.mark_dirty(cx);
                                    })),
                            )
                        }),
                    )
                    .child(
                        div().debug_selector(|| "local-models-only".into()).child(
                            gpui::component::switch::Switch::new("local-models-only")
                                .label("Local models only")
                                .checked(chat.local_models_only)
                                .on_change(cx.listener(|view, checked: &bool, _, cx| {
                                    view.draft.chat.local_models_only = *checked;
                                    view.rebuild_chat_choices();
                                    view.mark_dirty(cx);
                                })),
                        ),
                    ),
            );
        section = section.child(
            div().debug_selector(|| "advanced-details".into()).child(
                gpui::component::switch::Switch::new("advanced-details")
                    .label("Execution details")
                    .accessibility_label("Advanced: execution details and engines")
                    .checked(self.chooser.advanced_details)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.chooser.advanced_details = *checked;
                        cx.notify();
                    })),
            ),
        );
        if self.chooser.advanced_details
            && let Some(route) = &self.chooser.session_route
            && let Some(engine) = &self.chooser.session_details
        {
            section = section.child(
                div()
                    .debug_selector(|| "session-execution".into())
                    .child(format!("Session route: {route} · {engine}")),
            );
        }
        section = section.child(self.portable_lineup(cx));
        if !chat.local_models_only {
            section = section.child(div().text_color(theme.colors.warning).child(
                "Remote chat via Lemonade (cloud or another Lemonade): messages and tool results may leave this server. Auto stays local.",
            ));
        }
        if let Some(pin) = &chat.remote_chat {
            let state = self.remote_pin_status();
            section = section.child(format!(
                "Preview: {state} · {} · {}",
                pin.provider, pin.model
            ));
        } else {
            let Some(profiles) = self.chat_choices() else {
                let status = if self.chooser.refreshing {
                    "Checking…"
                } else {
                    "Not verified"
                };
                return section
                    .child(format!("Preview: {status}"))
                    .child(self.inventory(SetupRole::Chat, theme, cx));
            };
            let selection = profiles.preview(chat);
            let model = selection.profile.map_or_else(
                || "Unavailable".to_owned(),
                |p| {
                    format!(
                        "{} · {}",
                        self.preview_name(p),
                        Self::profile_backend_label(p)
                    )
                },
            );
            // Keep the preview on one row when space permits. Losing a row
            // on catalog expiry can move a model out from under a pending click.
            let mut preview = div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(format!("Preview: {model}"))
                .when(
                    selection.profile.is_none() || self.chooser.advanced_details,
                    |row| row.child(selection.reason),
                )
                .id("profile-preview")
                .tooltip({
                    let reason = selection.reason;
                    move |window, cx| Tooltip::new(reason).build(window, cx)
                });
            if self.chooser.advanced_details
                && let Some(p) = selection.profile
            {
                preview = preview.child(div().debug_selector(|| "preview-execution".into()).child(
                    format!(
                        "Route: {} · {} · {} / {}",
                        routing::route_label(p.class),
                        p.model,
                        p.recipe(),
                        p.backend()
                    ),
                ));
            }
            section = section.child(preview);
            if let Some(target) = profiles.configured_target()
                && let Some(catalog) = &self.chooser.catalog
                && let Some(artifact) = pending_artifact(catalog, &target.model)
            {
                section = section.child(artifact);
            }
            if !profiles.insufficient_capacity().is_empty() {
                let action = if chat.unpinned_auto() {
                    "Auto may choose a smaller model."
                } else {
                    "Only same-model fallback is allowed for a pinned model."
                };
                section = section.child(format!("Some routes exceed estimated memory. {action}"));
                if self.chooser.advanced_details {
                    section = section.children(profiles.insufficient_capacity().iter().map(
                        |(id, class)| {
                            format!(
                                "Insufficient memory: {id} · {}",
                                routing::route_label(*class)
                            )
                        },
                    ));
                }
            }
        }
        section.child(self.inventory(SetupRole::Chat, theme, cx))
    }
}

#[cfg(test)]
mod tests;
