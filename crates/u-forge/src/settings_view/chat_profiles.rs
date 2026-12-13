//! Ordinary chat preferences. Only the existing Settings save can publish a draft.

use super::*;
use u_forge_core::{
    ChatConfig,
    lemonade::{
        LemonadeServerCatalog,
        chat_selection::{ChatProfile, ChatProfiles},
        topology::InventoryStatus,
    },
    routing_policy::ManualRoutingPreference::{Performance, PowerSaver},
};

pub(crate) struct RefreshChatProfiles;
impl EventEmitter<RefreshChatProfiles> for SettingsView {}

pub(super) struct Chooser {
    saved: ChatConfig,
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
        self.saved.preferred_device == chat.preferred_device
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

fn summary(chat: &ChatConfig) -> String {
    let device = match chat.preferred_device {
        ChatDevice::Auto => "Auto",
        ChatDevice::Gpu => "GPU",
        ChatDevice::Npu => "NPU",
        ChatDevice::Cpu => "CPU",
    };
    match chat.active_device_config().model.as_deref() {
        Some(model) => format!("{device} · {model}"),
        None => format!("{device} · automatic model"),
    }
}

impl SettingsView {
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
            || self.draft.lemonade.hardware_profile_initialized
                != current.lemonade.hardware_profile_initialized
        {
            return Err(
                "The profile changed outside Settings. Discard this draft and reopen Settings.",
            );
        }
        if !self.chooser.applied.is_empty() {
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
                "Apply"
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
        let mut section = div().flex_none().flex().flex_col().gap(px(theme.metrics.space_2))
            .child(div().flex().items_center().justify_between()
                .child(div().text_size(theme.typography.body).child("Chat profile"))
                .child(div().debug_selector(|| "refresh-chat-profiles".into()).child(refresh)))
            .child(format!("Saved: {}", summary(&self.chooser.saved)))
            .child(format!("Draft: {}", summary(chat)))
            .children(self.chooser.applied.iter().filter(|p| p.device() != chat.preferred_device)
                .map(|p| format!("Also pinning {} · {}", routing::route_label(p.class), p.model)))
            .child(div().text_color(theme.colors.text_muted)
                .child("Apply changes the draft only. Save Settings stores the device and model, not the preset. Loading is checked separately."));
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
                        format!("{label}: "),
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
        if !self.chooser.matches_saved(chat) || !self.chooser.applied.is_empty() {
            section = section.child(
                Button::new("undo-chat", "Undo device and pin changes").on_click(cx.listener(
                    |view, _, _, cx| {
                        let saved = &view.chooser.saved;
                        view.draft.chat.preferred_device = saved.preferred_device.clone();
                        view.draft.chat.gpu.model = saved.gpu.model.clone();
                        view.draft.chat.npu.model = saved.npu.model.clone();
                        view.draft.chat.cpu.model = saved.cpu.model.clone();
                        view.chooser.applied.clear();
                        view.sync_pin_fields(cx);
                        view.mark_dirty(cx);
                    },
                )),
            );
        }
        section
    }
}

#[cfg(test)]
mod tests;
