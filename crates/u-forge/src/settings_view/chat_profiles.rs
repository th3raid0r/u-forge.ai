//! Ordinary chat preferences. Only the existing Settings save can publish a draft.

use super::*;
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
    session_retrieval: bool,
    session_route: Option<String>,
    restart_pending: bool,
    catalog: Option<LemonadeServerCatalog>,
    profiles: ChatProfiles,
    refreshing: bool,
    expanded: bool,
    // An applied pin stays in the draft even after selecting another device.
    // Revalidate *all* such pins, not just the last one clicked.
    applied: Vec<ChatProfile>,
}

impl Chooser {
    pub(super) fn new(saved: &ChatConfig) -> Self {
        Self {
            saved: saved.clone(),
            session_mode: saved.routing_preference,
            session_retrieval: saved.retrieval_preference().is_some(),
            session_route: None,
            restart_pending: false,
            catalog: None,
            profiles: ChatProfiles::default(),
            refreshing: false,
            expanded: false,
            applied: Vec::new(),
        }
    }

    pub(super) fn mark_saved(&mut self, chat: &ChatConfig) {
        self.saved = chat.clone();
        self.applied.clear();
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
    mode.map_or("Legacy", ManualRoutingPreference::label)
}

fn summary(chat: &ChatConfig) -> String {
    let device = match chat.preferred_device {
        ChatDevice::Auto => "Auto",
        ChatDevice::Gpu => "GPU",
        ChatDevice::Npu => "NPU",
        ChatDevice::Cpu => "CPU",
    };
    let mode = if chat.retrieval_preference().is_some() {
        format!(
            "{} for chat and retrieval",
            mode_name(chat.routing_preference)
        )
    } else {
        mode_name(chat.routing_preference).to_string()
    };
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
        self.chooser.session_retrieval = launch.retrieval_preference().is_some();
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
        if !self.chooser.matches_saved(&current.chat)
            || self.chooser.saved.route_retrieval != current.chat.route_retrieval
            || self.draft.lemonade.hardware_profile_initialized
                != current.lemonade.hardware_profile_initialized
        {
            return Err(
                "The profile changed outside Settings. Discard this draft and reopen Settings.",
            );
        }
        // Require fresh choices to extend a mode, not to roll it back.
        let extending = self.draft.chat.route_retrieval && !self.chooser.saved.route_retrieval;
        let changed_policy = self
            .draft
            .chat
            .routing_preference
            .filter(|_| extending || !self.chooser.matches_saved(&self.draft.chat));
        if !self.chooser.applied.is_empty() || changed_policy.is_some() {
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
            let choices = ChatProfiles::from_catalog(catalog, &self.draft);
            if let Some(mode) = changed_policy {
                let current = choices.resolve(mode, &self.draft.chat);
                if current != self.chooser.profiles.resolve(mode, &self.draft.chat) {
                    return Err(stale);
                }
                if current.profile.is_none() {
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

    fn sync_pin_fields(&self, cx: &mut Context<Self>) {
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
        label: String,
        profile: Option<&ChatProfile>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let device = profile.map_or(ChatDevice::Auto, ChatProfile::device);
        let previous = pin(&self.draft.chat, &device).map(str::to_owned);
        let mut description = label;
        let action = if let Some(profile) = profile {
            description.push_str(&format!(
                "{} · {}",
                routing::route_label(profile.class),
                profile.model
            ));
            if let Some(old) = previous.as_ref().filter(|old| **old != profile.model) {
                description.push_str(&format!(" (replaces {old})"));
                "Replace pin"
            } else {
                "Pin model"
            }
        } else if let Some(old) = &previous {
            description.push_str(&format!(" · clears GPU pin {old}"));
            "Clear GPU pin"
        } else {
            "Use Auto"
        };
        let profile = profile.cloned();
        let button =
            Button::new(id.clone(), action).on_click(cx.listener(move |view, _, _, cx| {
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
            .child(div().min_w_0().child(description))
            .child(
                div()
                    .flex_none()
                    .debug_selector(move || id.clone())
                    .child(button),
            )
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
                "Refresh choices"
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
            ("policy-legacy", None),
            ("policy-performance", Some(Performance)),
            ("policy-saver", Some(PowerSaver)),
        ]
        .into_iter()
        .map(|(id, mode)| {
            div().debug_selector(move || id.into()).child(
                Button::new(id, mode_name(mode))
                    .selected(chat.routing_preference == mode)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if view.draft.chat.routing_preference != mode {
                            view.draft.chat.routing_preference = mode;
                            if mode.is_none() {
                                view.draft.chat.route_retrieval = false;
                            }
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
                    .child(div().text_size(theme.typography.body).child("Chat profile"))
                    .child(
                        div()
                            .debug_selector(|| "refresh-chat-profiles".into())
                            .child(refresh),
                    ),
            )
            .child(format!(
                "Assistant selection: {}{} · {}",
                mode_name(self.chooser.session_mode),
                if self.chooser.session_retrieval {
                    " for chat and retrieval"
                } else {
                    ""
                },
                self.chooser
                    .session_route
                    .as_deref()
                    .unwrap_or("no chat route selected")
            ))
            .child(format!(
                "Saved{}: {}",
                if self.chooser.restart_pending {
                    " for restart"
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
            .child(
                div().debug_selector(|| "policy-retrieval".into()).child(
                    Button::new(
                        "policy-retrieval",
                        if chat.retrieval_preference().is_some() {
                            "Use chat mode for indexing and retrieval: On"
                        } else {
                            "Use chat mode for indexing and retrieval: Off"
                        },
                    )
                    .selected(chat.retrieval_preference().is_some())
                    .disabled(chat.routing_preference.is_none())
                    .on_click(cx.listener(|view, _, _, cx| {
                        if view.draft.chat.routing_preference.is_some() {
                            view.draft.chat.route_retrieval = !view.draft.chat.route_retrieval;
                            view.rebuild_chat_choices();
                            view.mark_dirty(cx);
                        }
                    })),
                ),
            )
            .child(format!("Draft: {}", summary(chat)))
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
            .child(div().text_color(theme.colors.text_muted).child(
                "Modes keep pins. Save and restart to switch. Chat loading is checked on send.",
            ));
        if let Some(mode) = chat.retrieval_preference() {
            section = section.child("Indexing and semantic search require a compatible, verified CPU llama.cpp model on the app-owned Linux server. Device limits still apply.");
            if mode.defers_gpu() {
                section = section.child("Power saver defers GPU-only indexing, queries and reranking. Existing vectors are kept. Keyword search stays available.");
            }
        }
        if let Some(mode) = chat.routing_preference {
            let selection = profiles.resolve(mode, chat);
            let route = selection.profile.map_or_else(
                || "Unavailable".to_owned(),
                |p| format!("{} · {}", routing::route_label(p.class), p.model),
            );
            section = section.child(format!("Next launch: {route}. {}", selection.reason));
        }
        if profiles.choices().is_empty() {
            section = section.child("No confirmed choices. Refresh or check downloaded chat models and installed backends in Lemonade Setup.");
        } else {
            for (mode, id, label) in [
                (Performance, "chat-performance", "Performance"),
                (PowerSaver, "chat-saver", "Power saver"),
            ] {
                section = if let Some(profile) = profiles.recommend(mode, chat) {
                    section.child(self.choice_row(
                        id.into(),
                        format!("{label} suggestion: "),
                        Some(profile),
                        cx,
                    ))
                } else {
                    section.child(
                        "Power saver: no eligible NPU or CPU model. GPU models are excluded.",
                    )
                };
            }
            section = section.child(
                div().debug_selector(|| "chat-exact".into()).child(
                    Button::new(
                        "chat-exact",
                        if self.chooser.expanded {
                            "Hide models"
                        } else {
                            "Choose a specific model"
                        },
                    )
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.chooser.expanded = !view.chooser.expanded;
                        cx.notify();
                    })),
                ),
            );
            if self.chooser.expanded {
                for (index, profile) in profiles.choices().iter().enumerate() {
                    section = section.child(self.choice_row(
                        format!("chat-model-{index}"),
                        String::new(),
                        Some(profile),
                        cx,
                    ));
                }
            }
        }
        section = section.child(self.choice_row(
            "chat-auto".into(),
            "Auto · keeps CPU and NPU pins".into(),
            None,
            cx,
        ));
        if !self.chooser.matches_saved(chat)
            || self.chooser.saved.route_retrieval != chat.route_retrieval
            || !self.chooser.applied.is_empty()
        {
            section = section.child(
                Button::new("undo-chat", "Undo mode, scope, device and pin changes").on_click(
                    cx.listener(|view, _, _, cx| {
                        let saved = &view.chooser.saved;
                        view.draft.chat.routing_preference = saved.routing_preference;
                        view.draft.chat.route_retrieval = saved.route_retrieval;
                        view.draft.chat.preferred_device = saved.preferred_device.clone();
                        view.draft.chat.gpu.model = saved.gpu.model.clone();
                        view.draft.chat.npu.model = saved.npu.model.clone();
                        view.draft.chat.cpu.model = saved.cpu.model.clone();
                        view.chooser.applied.clear();
                        view.rebuild_chat_choices();
                        view.sync_pin_fields(cx);
                        view.mark_dirty(cx);
                    }),
                ),
            );
        }
        section
    }
}

#[cfg(test)]
mod tests;
