//! Quick changes to the saved backend profiles, never the provider index.
use super::*;

#[cfg(test)]
mod tests;
use gpui::component::menu::PopupMenuItem;
use u_forge_core::config::BackendProfiles;
use u_forge_core::lemonade::{Capability, catalog::LogicalModelId};
use u_forge_core::routing_policy::ManualRoutingPreference as PowerMode;

struct ModelCandidate {
    profiles: BackendProfiles,
    route: ChatProfile,
    changes_session: bool,
}

impl AppView {
    fn model_label(&self, id: Option<&LogicalModelId>) -> String {
        let Some(id) = id else { return "Auto".into() };
        self.chat_catalog()
            .and_then(|catalog| catalog.logical_model(Capability::TextGeneration, id.as_str()))
            .map_or_else(
                || id.as_str().to_owned(),
                |model| model.display_name.to_owned(),
            )
    }

    fn model_candidate(
        &self,
        id: Option<&LogicalModelId>,
        cx: &App,
    ) -> Result<ModelCandidate, String> {
        let saved = self.saved_settings();
        let picker = saved.chat_picker();
        if self.uses_cpu_routing()
            || picker.lineup.is_empty()
            || id.is_some_and(|id| !picker.lineup.contains(id))
        {
            return Err("Review lineup in Settings".into());
        }
        if self.chat_panel.read(cx).model_switch_busy() {
            return Err("Wait for Assistant to finish".into());
        }
        if self.setup_installing
            || self
                .settings_view
                .as_ref()
                .is_some_and(|s| s.read(cx).dirty_for(true))
        {
            return Err("Resolve pending Backend Settings first".into());
        }
        if saved.chat.remote_chat.is_some() {
            return Err("Change remote selection in Settings".into());
        }
        let catalog = self
            .chat_catalog()
            .filter(|c| !c.topology_observation.is_stale())
            .ok_or("Refresh inventory in Settings")?;
        let mut pair = saved.backend_profiles();
        // Reapplying Auto after a refresh must not split an inherited picker.
        if picker.chat.as_ref() != id {
            pair.picker_mut(pair.active).chat = id.cloned();
        }
        let candidate = pair.project(saved);
        let profiles = ChatProfiles::from_catalog(catalog, &candidate);
        let selection = profiles.resolve(candidate.chat.mode(), &candidate.chat);
        let profile = selection
            .profile
            .filter(|p| id.is_none_or(|id| p.matches_choice(id)))
            .ok_or("Check device, pins and Downloads in Settings")?;
        let selector = ModelSelector::new(catalog, &candidate.models, &candidate.embedding);
        profile
            .selected_model(&selector)
            .ok_or("Refresh inventory in Settings")?;
        if let Some(connection) = &self.state.lemonade_connection
            && let Some(target) = pending_chat_download(connection, catalog, &profiles)
        {
            let ready = SettingsView::profile_backend_label(profile);
            let requested = SettingsView::profile_backend_label(target);
            return Err(if id.is_some() && ready != requested {
                format!("{ready} ready · choose {ready} in Settings")
            } else {
                format!("Review {} in Settings", target.model)
            });
        }
        Ok(ModelCandidate {
            profiles: pair,
            route: profile.clone(),
            changes_session: self.active_routes.as_ref().and_then(|r| r.chat.as_ref())
                != Some(profile),
        })
    }

    fn switch_model(
        &mut self,
        id: Option<&LogicalModelId>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let candidate = self.model_candidate(id, cx)?;
        if self.saved_settings().chat.logical_model.as_ref() == id && !candidate.changes_session {
            return Ok(());
        }
        self.save_quick_choice(&candidate.profiles, cx)
            .map_err(|error| format!("Could not switch model: {error}"))
    }

    pub(in crate::app_view) fn switch_power_profile(
        &mut self,
        mode: PowerMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.uses_cpu_routing() {
            if let Some(session) = &self.cpu_chat {
                use u_forge_core::routing_activation::RoutingMode;
                session.request_mode(match mode {
                    PowerMode::Performance => RoutingMode::Performance,
                    PowerMode::PowerSaver => RoutingMode::PowerSaver,
                });
            }
            return;
        }
        let mut profiles = self.saved_settings().backend_profiles();
        if profiles.active == mode {
            return;
        }
        if let Some(settings) = self.settings_view.clone()
            && settings.read(cx).dirty_for(true)
        {
            self.open_backend_settings(window, cx);
            settings.update(cx, |settings, cx| {
                settings.set_error(
                    "Save or discard backend edits before switching profiles.".into(),
                    cx,
                );
            });
            return;
        }
        profiles.active = mode;
        if let Err(error) = self.save_quick_choice(&profiles, cx) {
            self.state.data_status = Some(format!("Could not switch power profile: {error}"));
            cx.notify();
        }
    }

    fn save_quick_choice(
        &mut self,
        profiles: &BackendProfiles,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let saved = self.saved_settings().persist_backend_profiles(profiles)?;
        self.profile_limit_pending |=
            saved.lemonade.max_loaded_models != self.saved_settings().lemonade.max_loaded_models;
        if let Some(settings) = &self.settings_view {
            settings.update(cx, |view, cx| view.rebase_backend(&saved, cx));
        }
        self.saved_config = Some(saved);
        // Keep the existing acquisition review unchanged. Even default
        // retrieval setup can install components during ordinary Save.
        self.profile_discovery_only = true;
        self.restart_live_profile(cx);
        Ok(())
    }

    pub(crate) fn open_model_menu(
        &mut self,
        position: gpui::Point<gpui::Pixels>,
        focus: gpui::FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = self.saved_settings();
        if saved.chat_picker().lineup.is_empty() {
            window.dispatch_action(Box::new(crate::actions::OpenLemonadeSetup), cx);
            return;
        }
        if self
            .chat_catalog()
            .is_none_or(|catalog| catalog.topology_observation.is_stale())
            && !self.chat_panel.read(cx).model_switch_busy()
            && let Some(connection) = self.state.lemonade_connection.clone()
        {
            // Inventory expires after 30 seconds. Don't send an otherwise
            // eligible user back to Settings just because they were typing.
            self.menu = Some(crate::ui::popup::Popup::open(
                position,
                focus.clone(),
                window,
                cx,
                |view| &mut view.menu,
                |menu| menu.item(PopupMenuItem::new("Refreshing models…").disabled(true)),
            ));
            let popup = window.focused(cx);
            let generation = self.lemonade_init_generation;
            let had_models = self.had_models();
            let runtime = self.state.tokio_rt.clone();
            cx.spawn_in(window, async move |this, cx| {
                let client = connection.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move { runtime.block_on(read_inventory(client, had_models)) })
                    .await;
                this.update_in(cx, |view, window, cx| {
                    if view.menu.is_none() || window.focused(cx) != popup {
                        return;
                    }
                    view.menu = None;
                    if generation == view.lemonade_init_generation
                        && view
                            .state
                            .lemonade_connection
                            .as_ref()
                            .is_some_and(|c| Arc::ptr_eq(c, &connection))
                        && let Ok(catalog) = result
                    {
                        view.publish_catalog(catalog, cx);
                    }
                    view.show_model_choices(position, focus, window, cx);
                })
                .ok();
            })
            .detach();
            return;
        }
        self.show_model_choices(position, focus, window, cx);
    }

    fn show_model_choices(
        &mut self,
        position: gpui::Point<gpui::Pixels>,
        focus: gpui::FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = self.saved_settings();
        let current = saved.chat.logical_model.as_ref();
        let picker = saved.chat_picker();
        let rows = std::iter::once(None)
            .chain(picker.lineup.iter().map(Some))
            .map(|id| {
                let mut label = self.model_label(id);
                let checked = id == current;
                let candidate = self.model_candidate(id, cx);
                match &candidate {
                    Err(reason) => label.push_str(&format!(" — {reason}")),
                    Ok(choice) => {
                        let apply = checked && choice.changes_session;
                        if id.is_none() || apply {
                            let profile = &choice.route;
                            let action = if apply { "Apply " } else { "" };
                            label.push_str(&format!(
                                " — {action}{} · {}",
                                profile.model,
                                SettingsView::profile_backend_label(profile)
                            ));
                        }
                    }
                }
                let owner = cx.weak_entity();
                let id = id.cloned();
                PopupMenuItem::new(label)
                    .checked(checked)
                    .disabled(candidate.is_err())
                    .on_click(move |_, _, cx| {
                        owner
                            .update(cx, |view, cx| {
                                if let Err(reason) = view.switch_model(id.as_ref(), cx) {
                                    view.state.data_status = Some(reason);
                                    cx.notify();
                                }
                            })
                            .ok();
                    })
            })
            .collect::<Vec<_>>();
        let outside = current
            .filter(|id| !picker.lineup.contains(id))
            .map(|id| self.model_label(Some(id)));
        self.menu = Some(crate::ui::popup::Popup::open(
            position,
            focus,
            window,
            cx,
            |view| &mut view.menu,
            |mut menu| {
                if let Some(label) = outside {
                    menu = menu
                        .item(PopupMenuItem::new(format!("Current: {label}")).disabled(true))
                        .separator();
                }
                for item in rows {
                    menu = menu.item(item);
                }
                menu.accessibility_label("Assistant models")
                    .max_w(gpui::px(520.))
                    .scrollable(true)
                    .separator()
                    .item(
                        PopupMenuItem::new("Manage models…")
                            .action(Box::new(crate::actions::OpenLemonadeSetup)),
                    )
            },
        ));
    }
}
