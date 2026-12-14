//! Ordinary chat preferences. Only the existing Settings save can publish a draft.

use super::*;
use crate::setup_panel::SetupChatTarget;
use u_forge_core::{
    ChatConfig,
    lemonade::{
        LemonadeServerCatalog,
        chat_selection::{ChatProfile, ChatProfiles},
        topology::InventoryStatus,
    },
    routing_policy::ManualRoutingPreference::{self, Performance, PowerSaver},
};

pub(crate) struct RefreshChatProfiles;
impl EventEmitter<RefreshChatProfiles> for SettingsView {}

pub(super) struct Chooser {
    saved: ChatConfig,
    session_mode: Option<ManualRoutingPreference>,

    session_route: Option<String>,
    restart_pending: bool,
    live_pending: bool,
    catalog: Option<LemonadeServerCatalog>,
    profiles: ChatProfiles,
    refreshing: bool,
    // An applied pin stays in the draft even after selecting another device.
    // Revalidate *all* such pins, not just the last one clicked.
    applied: Vec<ChatProfile>,
    // A registration can be selected before its weights are cached. Never
    // pass it to resolution as a runnable ChatProfile.
    uncached: Vec<(ChatDevice, SetupChatTarget)>,
}

impl Chooser {
    pub(super) fn new(saved: &ChatConfig) -> Self {
        Self {
            saved: saved.clone(),
            session_mode: saved.routing_preference,

            session_route: None,
            restart_pending: false,
            live_pending: false,
            catalog: None,
            profiles: ChatProfiles::default(),
            refreshing: false,
            applied: Vec::new(),
            uncached: Vec::new(),
        }
    }

    pub(super) fn mark_saved(&mut self, chat: &ChatConfig) {
        self.saved = chat.clone();
        self.applied.clear();
        self.uncached.clear();
    }

    fn matches_saved(&self, chat: &ChatConfig) -> bool {
        self.saved.routing_preference == chat.routing_preference
            && self.saved.preferred_device == chat.preferred_device
            && self.saved.gpu.model == chat.gpu.model
            && self.saved.npu.model == chat.npu.model
            && self.saved.cpu.model == chat.cpu.model
    }

    pub(super) fn untrack(&mut self, device: ChatDevice) {
        self.applied.retain(|profile| profile.device() != device);
        self.uncached.retain(|(slot, _)| *slot != device);
    }
}

fn pin<'a>(chat: &'a ChatConfig, device: &ChatDevice) -> Option<&'a str> {
    match device {
        ChatDevice::Auto | ChatDevice::Gpu => &chat.gpu,
        ChatDevice::Cpu => &chat.cpu,
        ChatDevice::Npu => &chat.npu,
    }
    .model
    .as_deref()
}

fn mode_name(mode: Option<ManualRoutingPreference>) -> &'static str {
    mode.unwrap_or(Performance).label()
}

fn summary(chat: &ChatConfig) -> String {
    let device = match chat.preferred_device {
        ChatDevice::Auto => "Auto",
        ChatDevice::Gpu => "GPU",
        ChatDevice::Npu => "NPU",
        ChatDevice::Cpu => "CPU",
    };
    let mode = chat.mode().label();
    match chat.active_device_config().model.as_deref() {
        Some(model) => format!("{mode} · {device} · pin: {model}"),
        None => format!("{mode} · {device} · automatic model"),
    }
}

impl SettingsView {
    pub(crate) fn track_chat_session(
        &mut self,
        panel: &gpui::Entity<crate::chat_panel::ChatPanel>,
        launch: &ChatConfig,
        pending: bool,
        cx: &mut Context<Self>,
    ) {
        self.chooser.session_mode = launch.routing_preference;

        self.chooser.session_route = panel.read(cx).selected_chat_route();
        self.chooser.restart_pending = pending;
        self._subscriptions
            .push(cx.observe(panel, |view, panel, cx| {
                let route = panel.read(cx).selected_chat_route();
                if route != view.chooser.session_route {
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

    pub(crate) fn set_restart_pending(&mut self, pending: bool, cx: &mut Context<Self>) {
        self.chooser.restart_pending = pending;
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

    pub(crate) fn sync_chat_catalog(
        &mut self,
        catalog: Option<&LemonadeServerCatalog>,
        cx: &mut Context<Self>,
    ) {
        // A pending explicit refresh owns its own completion and error state.
        if !self.chooser.refreshing {
            self.set_chat_catalog(catalog.cloned(), cx);
        }
    }

    pub(crate) fn set_chat_catalog(
        &mut self,
        catalog: Option<LemonadeServerCatalog>,
        cx: &mut Context<Self>,
    ) {
        if self.chooser.refreshing {
            self.status = None;
        }
        if let (Some(service), Some(catalog)) = (&self.service, &catalog) {
            service.update(cx, |state, _| state.refresh_catalog(catalog));
        }
        self.chooser.catalog = catalog;
        self.rebuild_chat_choices();
        self.chooser.refreshing = false;
        cx.notify();
    }

    pub(crate) fn validate_chat_profiles(
        &self,
        current: &AppConfig,
        catalog: Option<&LemonadeServerCatalog>,
    ) -> Result<(), &'static str> {
        self.validate_profile_change(current, catalog, false)
    }

    pub(crate) fn validate_setup_draft(
        &self,
        current: &AppConfig,
        catalog: &LemonadeServerCatalog,
    ) -> Result<(), &'static str> {
        // Setup separately checks its selected download, which need not be runnable yet.
        self.validate_profile_change(current, Some(catalog), true)
    }

    fn validate_profile_change(
        &self,
        current: &AppConfig,
        catalog: Option<&LemonadeServerCatalog>,
        provisioning: bool,
    ) -> Result<(), &'static str> {
        if !self.chooser.matches_saved(&current.chat)
            || self.draft.lemonade.hardware_profile_initialized
                != current.lemonade.hardware_profile_initialized
        {
            return Err(
                "The profile changed outside Settings. Discard this draft and reopen Settings.",
            );
        }
        let changed_policy = (!provisioning && !self.chooser.matches_saved(&self.draft.chat))
            .then(|| self.draft.chat.mode());
        if !self.chooser.applied.is_empty()
            || !self.chooser.uncached.is_empty()
            || changed_policy.is_some()
        {
            let stale = "Chat choices changed or expired. Refresh choices and check the pins, or undo chat changes.";
            let catalog = catalog.ok_or(stale)?;
            if self.chooser.refreshing
                || !self
                    .chooser
                    .catalog
                    .as_ref()
                    .is_some_and(|previous| previous.base_url == catalog.base_url)
            {
                return Err(stale);
            }
            let mut pending = false;
            for (slot, target) in &self.chooser.uncached {
                if target.validate(catalog).is_err()
                    || pin(&self.draft.chat, slot) != Some(&target.id)
                {
                    return Err(stale);
                }
                if self.draft.chat.active_device_config().model.as_ref() == Some(&target.id)
                    && catalog
                        .models
                        .iter()
                        .any(|m| m.id == target.id && !m.downloaded)
                {
                    crate::setup_panel::manual_setup_backend(&self.draft, catalog, &target.id)
                        .map_err(|_| stale)?;
                    if !u_forge_core::lemonade::chat_selection::recipe_supports_device(
                        &target.recipe,
                        &self.draft.chat.preferred_device,
                    ) {
                        return Err("Choose a compatible chat device before saving.");
                    }
                    pending = true;
                }
            }
            let choices = ChatProfiles::from_catalog(catalog, &self.draft);
            if let Some(mode) = changed_policy {
                let current = choices.resolve(mode, &self.draft.chat);
                if current.profile.is_none() && !self.chooser.applied.is_empty() {
                    return Err(stale);
                }
                if current != self.chooser.profiles.resolve(mode, &self.draft.chat) {
                    return Err(stale);
                }
                if current.profile.is_none() && !pending {
                    return Err(current.reason);
                }
            }
            for profile in &self.chooser.applied {
                if !choices.choices().contains(profile)
                    || pin(&self.draft.chat, &profile.device()) != Some(&profile.model)
                {
                    return Err(stale);
                }
            }
        }
        Ok(())
    }

    pub(super) fn sync_pin_fields(&self, cx: &mut Context<Self>) {
        for (field, pin) in [
            (&self.gpu_model, &self.draft.chat.gpu.model),
            (&self.npu_model, &self.draft.chat.npu.model),
            (&self.cpu_model, &self.draft.chat.cpu.model),
        ] {
            let value = pin.as_deref().unwrap_or_default();
            if field.read(cx).content != value {
                field.update(cx, |field, cx| field.set_content(value, cx));
            }
        }
    }

    // The picker uses the catalog and model policy. Device and pin edits
    // only affect ranking; Save independently reassesses the current catalog.
    pub(super) fn rebuild_chat_choices(&mut self) {
        self.chooser.profiles = self
            .chooser
            .catalog
            .as_ref()
            .map(|catalog| ChatProfiles::from_catalog(catalog, &self.draft))
            .unwrap_or_default()
    }

    fn chat_choices(&self) -> Option<&ChatProfiles> {
        let catalog = self.chooser.catalog.as_ref()?;
        (catalog.topology().inventory_status() == InventoryStatus::Reported)
            .then_some(&self.chooser.profiles)
    }

    fn choice_row(
        &self,
        id: String,
        profile: Option<&ChatProfile>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let device = profile.map_or(ChatDevice::Auto, ChatProfile::device);
        let previous = pin(&self.draft.chat, &device).map(str::to_owned);
        let selected = self.draft.chat.preferred_device == device
            && previous.as_deref() == profile.map(|p| p.model.as_str());
        let description = profile.map_or_else(
            || {
                if previous.is_some() {
                    "Auto · clear GPU pin".to_owned()
                } else {
                    "Auto".to_owned()
                }
            },
            |p| format!("{} · {}", routing::route_label(p.class), p.model),
        );
        let action = if selected {
            "Selected"
        } else if previous.is_some() {
            "Replace"
        } else {
            "Select"
        };
        let cache = profile.and_then(|profile| {
            let service = self.service.as_ref()?;
            let model = crate::setup_panel::SetupChatTarget::capture(
                self.chooser.catalog.as_ref()?,
                &profile.model,
            )
            .ok()?;
            Some(service.read(cx).cache_control(
                service,
                format!("cache-{id}"),
                crate::setup_panel::CacheTarget::Chat(model),
                true,
                UiTheme::get(cx),
            ))
        });
        let profile = profile.cloned();
        let button = Button::new(id.clone(), action)
            .selected(selected)
            .tooltip(description.clone())
            .on_click(cx.listener(move |view, _, _, cx| {
                if pin(&view.draft.chat, &device) != previous.as_deref()
                    || profile.as_ref().is_some_and(|p| {
                        view.chat_choices()
                            .is_none_or(|choices| !choices.choices().contains(p))
                    })
                {
                    view.set_error(
                        "Chat choices changed. Refresh and review before applying.".into(),
                        cx,
                    );
                    return;
                }
                if view.chooser.matches_saved(&view.draft.chat)
                    && view.draft.chat.preferred_device == device
                    && previous.as_deref() == profile.as_ref().map(|p| p.model.as_str())
                {
                    return;
                }
                view.draft.chat.preferred_device = device.clone();
                view.draft.chat.active_device_config_mut().model =
                    profile.as_ref().map(|p| p.model.clone());
                view.chooser.untrack(if device == ChatDevice::Auto {
                    ChatDevice::Gpu
                } else {
                    device.clone()
                });
                if view.chooser.matches_saved(&view.draft.chat) {
                    view.chooser.applied.clear();
                } else if let Some(profile) = &profile {
                    view.chooser.applied.push(profile.clone());
                }
                view.sync_pin_fields(cx);
                view.mark_dirty(cx);
            }));
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .flex_none()
            .child(div().min_w_0().flex_1().truncate().child(description))
            .child(
                div()
                    .flex_none()
                    .debug_selector(move || id.clone())
                    .child(button),
            )
            .children(cache)
    }

    fn pending_models(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        use crate::setup_panel::CacheTarget;
        use u_forge_core::lemonade::setup_chat_models;
        let (Some(catalog), Some(service)) = (&self.chooser.catalog, &self.service) else {
            return Vec::new();
        };
        let theme = *UiTheme::get(cx);
        let state = service.read(cx);
        let mut models = setup_chat_models(catalog);
        models.sort_by_key(|m| (!m.downloaded, !state.recommended(&m.id)));
        models
            .into_iter()
            .filter(|model| {
                !self
                    .chooser
                    .profiles
                    .choices()
                    .iter()
                    .any(|profile| profile.model == model.id)
            })
            .filter_map(|model| {
                let target = SetupChatTarget::capture(catalog, &model.id).ok()?;
                let id = model.id.clone();
                let selected = self.draft.chat.active_device_config().model.as_ref() == Some(&id);
                let select = format!("select-{id}");
                let cache = service.read(cx).cache_control(
                    service,
                    format!("cache-{id}"),
                    CacheTarget::Chat(target.clone()),
                    model.downloaded,
                    &theme,
                );
                let device = match model.recipe.as_str() {
                    "flm" => ChatDevice::Npu,
                    "llamacpp"
                        if self.draft.chat.preferred_device == ChatDevice::Cpu
                            || self.draft.chat.mode().defers_gpu() =>
                    {
                        ChatDevice::Cpu
                    }
                    "llamacpp" if self.draft.chat.preferred_device == ChatDevice::Auto => {
                        ChatDevice::Auto
                    }
                    _ => ChatDevice::Gpu,
                };
                let label = if model.downloaded {
                    "Check engine"
                } else {
                    &model.recipe
                };
                let tip = format!("{} · {label}", model.id);
                let button =
                    Button::new(select.clone(), if selected { "Selected" } else { "Select" })
                        .selected(selected)
                        .tooltip(format!("Pin {} · {device:?}", model.id))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if !view
                                .chooser
                                .catalog
                                .as_ref()
                                .is_some_and(|catalog| target.validate(catalog).is_ok())
                            {
                                view.set_error("Registration changed. Recheck models.".into(), cx);
                                return;
                            }
                            let slot = if device == ChatDevice::Auto {
                                ChatDevice::Gpu
                            } else {
                                device.clone()
                            };
                            view.chooser.untrack(slot.clone());
                            view.chooser.uncached.push((slot, target.clone()));
                            view.draft.chat.preferred_device = device.clone();
                            view.draft.chat.active_device_config_mut().model = Some(id.clone());
                            view.sync_pin_fields(cx);
                            view.mark_dirty(cx);
                        }));
                Some(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_color(if model.downloaded {
                                    theme.colors.text
                                } else {
                                    theme.colors.text_muted
                                })
                                .child(tip),
                        )
                        .child(
                            div()
                                .flex_none()
                                .debug_selector(move || select.clone())
                                .child(button),
                        )
                        .child(cache)
                        .into_any_element(),
                )
            })
            .collect()
    }

    pub(super) fn chat_profile_section(
        &self,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let empty = ChatProfiles::default();
        let profiles = self.chat_choices().unwrap_or(&empty);
        let chat = &self.draft.chat;
        let refresh = Button::new(
            "refresh-chat-profiles",
            if self.chooser.refreshing {
                "Refreshing…"
            } else {
                "Refresh"
            },
        )
        .disabled(self.chooser.refreshing)
        .on_click(cx.listener(|view, _, _, cx| {
            view.chooser.refreshing = true;
            view.chooser.catalog = None;
            cx.emit(RefreshChatProfiles);
            cx.notify();
        }));
        let policy_buttons = [
            ("policy-performance", Some(Performance)),
            ("policy-saver", Some(PowerSaver)),
        ]
        .into_iter()
        .map(|(id, mode)| {
            div().debug_selector(move || id.into()).child(
                Button::new(id, mode_name(mode))
                    .selected(Some(chat.mode()) == mode)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if view.draft.chat.routing_preference != mode {
                            view.draft.chat.routing_preference = mode;

                            view.rebuild_chat_choices();
                            view.mark_dirty(cx);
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
                    .items_center()
                    .justify_between()
                    .child(div().text_size(theme.typography.body).child("Chat"))
                    .child(
                        div()
                            .debug_selector(|| "refresh-chat-profiles".into())
                            .child(refresh),
                    ),
            )
            .child(format!(
                "This session: {} · {}",
                mode_name(self.chooser.session_mode),
                self.chooser
                    .session_route
                    .as_deref()
                    .unwrap_or("no chat route selected")
            ))
            .child(format!(
                "Saved{}: {}",
                if self.chooser.live_pending {
                    " (pending)"
                } else if self.chooser.restart_pending {
                    " (restart pending)"
                } else {
                    ""
                },
                summary(&self.chooser.saved)
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .children(policy_buttons),
            )
            .when(!self.chooser.matches_saved(chat), |section| {
                section.child(format!("Requested: {}", summary(chat)))
            })
            .children(
                self.chooser
                    .applied
                    .iter()
                    .filter(|p| p.device() != chat.preferred_device)
                    .map(|p| {
                        format!(
                            "Also pinning {} · {}",
                            routing::route_label(p.class),
                            p.model
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child("Preferred device")
                    .child(
                        div().debug_selector(|| "chat-device".into()).child(
                            Button::new("chat-device", format!("{:?}", chat.preferred_device))
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.draft.chat.preferred_device =
                                        match view.draft.chat.preferred_device {
                                            ChatDevice::Auto => ChatDevice::Gpu,
                                            ChatDevice::Gpu => ChatDevice::Npu,
                                            ChatDevice::Npu => ChatDevice::Cpu,
                                            ChatDevice::Cpu => ChatDevice::Auto,
                                        };
                                    view.mark_dirty(cx);
                                })),
                        ),
                    ),
            );
        let mode = chat.mode();
        {
            let selection = profiles.resolve(mode, chat);
            let route = selection.profile.map_or_else(
                || "Unavailable".to_owned(),
                |p| format!("{} · {}", routing::route_label(p.class), p.model),
            );
            section = section.child(format!("Preview: {route}. {}", selection.reason));
        }
        let pending = self.pending_models(cx);
        let mut list = div()
            .id("chat-inventory")
            .debug_selector(|| "chat-inventory".into())
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(theme.metrics.space_1))
            .max_h(theme.metrics.control_height * 6.)
            .overflow_y_scroll();
        for (index, profile) in profiles.choices().iter().enumerate() {
            list = list.child(self.choice_row(format!("chat-model-{index}"), Some(profile), cx));
        }
        if pending.is_empty() && profiles.choices().is_empty() {
            section = section.child("No models reported. Check engines and recheck Lemonade.");
        }
        section = section.child(list.children(pending)).child(self.choice_row(
            "chat-auto".into(),
            None,
            cx,
        ));
        if !self.chooser.matches_saved(chat) || !self.chooser.applied.is_empty() {
            section = section.child(Button::new("undo-chat", "Undo profile changes").on_click(
                cx.listener(|view, _, _, cx| {
                    let saved = &view.chooser.saved;
                    view.draft.chat.routing_preference = saved.routing_preference;

                    view.draft.chat.preferred_device = saved.preferred_device.clone();
                    view.draft.chat.gpu.model = saved.gpu.model.clone();
                    view.draft.chat.npu.model = saved.npu.model.clone();
                    view.draft.chat.cpu.model = saved.cpu.model.clone();
                    view.chooser.applied.clear();
                    view.chooser.uncached.clear();
                    view.rebuild_chat_choices();
                    view.sync_pin_fields(cx);
                    view.mark_dirty(cx);
                }),
            ));
        }
        section
    }
}

#[cfg(test)]
mod tests;
