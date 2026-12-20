//! Chat controls edit the active profile. File actions always address one registration.
use super::*;
use gpui::assets::IconName as Glyph;
use gpui::component::{checkbox::Checkbox, radio::Radio};
use u_forge_core::{
    config::{ChatBackend, ChatLineup, ChatPicker, LegacyModelSlot as Slot},
    lemonade::{
        catalog::{LogicalCandidate, LogicalModel, LogicalModelId},
        selector::retrieval::configured_registration,
    },
};

pub(super) fn capability(role: SetupRole) -> Capability {
    match role {
        SetupRole::Chat => Capability::TextGeneration,
        SetupRole::Reranking => Capability::Reranking,
        _ => Capability::Embedding,
    }
}
pub(super) fn shared(config: &AppConfig, role: SetupRole) -> Option<&LogicalModelId> {
    match role {
        SetupRole::Chat => config.chat.logical_model.as_ref(),
        SetupRole::Reranking => config.logical_reranking.as_ref(),
        SetupRole::HighQualityEmbedding => config.logical_high_quality.as_ref(),
        _ => config.logical_standard.as_ref(),
    }
}
fn slots(role: SetupRole) -> Vec<Slot> {
    match role {
        SetupRole::Chat => [
            ExecutionTarget::Gpu,
            ExecutionTarget::Cpu,
            ExecutionTarget::Npu,
        ]
        .map(Slot::Chat)
        .to_vec(),
        SetupRole::Reranking => vec![Slot::Reranking],
        SetupRole::HighQualityEmbedding => vec![Slot::HighQuality],
        _ => vec![Slot::Standard],
    }
}
fn name(catalog: Option<&LemonadeServerCatalog>, role: SetupRole, id: &LogicalModelId) -> String {
    catalog
        .and_then(|c| c.logical_model(capability(role), id.as_str()))
        .map_or_else(
            || format!("{} · unavailable or offline", id.as_str()),
            |m| m.display_name.to_owned(),
        )
}
// Reserve the same tracks in the header, logical rows and file details.
// Only the name grows; no label or implementation count can move an action.
fn track() -> gpui::Div {
    div().flex_none().w(px(128.)).flex().justify_center()
}

fn inventory_row() -> gpui::Div {
    div().flex_none().flex().items_center().gap_2()
}

pub(super) fn headings(role: SetupRole, theme: &UiTheme) -> gpui::Div {
    inventory_row()
        .pr(Scrollbar::width())
        .text_size(theme.typography.caption)
        .text_color(theme.colors.text_muted)
        .child(div().flex_1().child(if role == SetupRole::Chat {
            "Assistant models"
        } else {
            "Model"
        }))
        .when(role == SetupRole::Chat, |row| {
            row.child(track().child("Backend"))
        })
        .child(track().child("Model files"))
}

impl SettingsView {
    fn edit_portable(&mut self, edit: impl FnOnce(&mut BackendProfiles), cx: &mut Context<Self>) {
        let mut pair = self.draft.backend_profiles();
        edit(&mut pair);
        if pair != self.draft.backend_profiles() {
            self.draft = pair.project(&self.draft);
            self.rebuild_chat_choices();
            self.mark_dirty(cx);
        }
    }
    fn default_control(
        &self,
        role: SetupRole,
        id: Option<LogicalModelId>,
        label: String,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let key = format!(
            "base-{role:?}-{}",
            id.as_ref().map_or("auto", LogicalModelId::as_str)
        );
        let checked = shared(&self.draft, role) == id.as_ref();
        let hit = div().debug_selector({
            let key = key.clone();
            move || key.clone()
        });
        if role == SetupRole::Chat {
            let action = "Use Auto";
            return hit
                .child(
                    Button::new(key)
                        .label(action)
                        .accessibility_label(format!("{action}: {label}"))
                        .disabled(checked)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.choose_default(role, id.as_ref(), cx)
                        })),
                )
                .into_any_element();
        }
        hit.min_w_0()
            .overflow_hidden()
            .child(
                Radio::new(key)
                    .checked(checked)
                    .accessibility_label(format!("{role:?}: {label}"))
                    .tooltip(label.clone())
                    .child(div().min_w_0().truncate().child(label))
                    .on_change(cx.listener(move |view, _, _, cx| {
                        view.choose_default(role, id.as_ref(), cx)
                    })),
            )
            .into_any_element()
    }

    fn choose_default(
        &mut self,
        role: SetupRole,
        id: Option<&LogicalModelId>,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = id
            && !self
                .chooser
                .catalog
                .as_ref()
                .is_some_and(|c| c.logical_model(capability(role), id.as_str()).is_some())
        {
            self.set_error("Catalog changed. Recheck models.".into(), cx);
            return;
        }
        self.edit_portable(
            |pair| {
                *match role {
                    SetupRole::Chat => &mut pair.picker_mut(pair.active).chat,
                    SetupRole::Reranking => &mut pair.logical.reranking,
                    SetupRole::HighQualityEmbedding => &mut pair.logical.high_quality,
                    _ => &mut pair.logical.standard,
                } = id.cloned()
            },
            cx,
        );
    }

    pub(in crate::settings_view::chat_profiles) fn backend_options(
        routes: &ChatProfiles,
        mode: ManualRoutingPreference,
        id: &LogicalModelId,
    ) -> Vec<ChatBackend> {
        let mut options = Vec::new();
        for route in routes.choices() {
            if route.matches_choice(id)
                && !(mode.defers_gpu() && route.device() == ChatDevice::Gpu)
                && let Some(choice) = ChatBackend::from_route(route.recipe(), route.backend())
                && !options.contains(&choice)
            {
                options.push(choice);
            }
        }
        options
    }

    pub(crate) fn chat_backend_label(value: Option<ChatBackend>) -> &'static str {
        match value {
            None => "Auto",
            Some(ChatBackend::Flm) => "FLM",
            Some(ChatBackend::Gufo) => "Gufo",
            Some(ChatBackend::Loom) => "Loom",
            Some(ChatBackend::Cpu) => "CPU",
            Some(ChatBackend::Cuda) => "CUDA",
            Some(ChatBackend::Rocm) => "ROCm",
            Some(ChatBackend::Vulkan) => "Vulkan",
            Some(ChatBackend::Metal) => "Metal",
        }
    }

    fn backend_control(
        &self,
        id: LogicalModelId,
        picker: &ChatPicker,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        use gpui::component::menu::PopupMenuItem;
        let label = Self::chat_backend_label;
        let current = picker.backends.get(&id).copied();
        let mode = self.draft.chat.mode();
        let key = format!("backend-Chat-{}", id.as_str());
        let button = Button::new(key.clone())
            .label(format!("{} ▾", label(current)))
            .accessibility_label(format!(
                "{} backend for {}: {}",
                mode.label(),
                id.as_str(),
                label(current)
            ))
            .on_click(
                cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                    view.recheck_expired_catalog(cx);
                    let choices = Self::backend_options(&view.chooser.menu_profiles, mode, &id);
                    let items = std::iter::once(None)
                        .chain(choices.into_iter().map(Some))
                        .map(|choice| {
                            let id = id.clone();
                            PopupMenuItem::new(label(choice))
                                .checked(choice == current)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if view.draft.chat.mode() != mode || choice == current {
                                        return;
                                    }
                                    view.edit_portable(
                                        |pair| {
                                            let map = &mut pair.picker_mut(mode).backends;
                                            match choice {
                                                Some(choice) => map.insert(id.clone(), choice),
                                                None => map.remove(&id),
                                            };
                                        },
                                        cx,
                                    );
                                }))
                        })
                        .collect::<Vec<_>>();
                    let id = id.clone();
                    let pin = PopupMenuItem::new("Pin this model").on_click(cx.listener(
                        move |view, _, _, cx| {
                            if view.draft.chat.mode() == mode {
                                view.choose_default(SetupRole::Chat, Some(&id), cx);
                            }
                        },
                    ));
                    let target = window.focused(cx).unwrap_or_else(|| view.focus.clone());
                    view.chooser.backend_menu = Some(crate::ui::popup::Popup::open(
                        event.position(),
                        target,
                        window,
                        cx,
                        |view| &mut view.chooser.backend_menu,
                        |menu| {
                            items
                                .into_iter()
                                .fold(menu, |menu, item| menu.item(item))
                                .separator()
                                .item(pin)
                        },
                    ));
                }),
            );
        track().child(div().debug_selector(move || key.clone()).child(button))
    }

    fn lineup_checkbox(
        &self,
        picker: &ChatPicker,
        model: &LogicalModel<'_>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let id = model.id.clone();
        let label = model.display_name.to_owned();
        let key = format!("favorite-Chat-{}", id.as_str());
        let members: Vec<_> = picker
            .lineup
            .iter()
            .filter(|entry| model.represents(entry))
            .cloned()
            .collect();
        let included = !members.is_empty();
        div()
            .min_w_0()
            .overflow_hidden()
            .debug_selector({
                let key = key.clone();
                move || key.clone()
            })
            .child(
                Checkbox::new(key)
                    .checked(included)
                    .disabled(!included && picker.lineup.len() >= ChatLineup::LIMIT)
                    .accessibility_label(format!("Assistant lineup: {label}"))
                    .tooltip(label.clone())
                    .child(div().min_w_0().truncate().child(label))
                    .on_change(cx.listener(move |view, checked: &bool, _, cx| {
                        if *checked
                            && !view.chooser.catalog.as_ref().is_some_and(|c| {
                                c.logical_model(Capability::TextGeneration, id.as_str())
                                    .is_some()
                            })
                        {
                            view.set_error("Catalog changed. Recheck models.".into(), cx);
                            return;
                        }
                        view.edit_portable(
                            |pair| {
                                let lineup = &mut pair.picker_mut(pair.active).lineup;
                                if !*checked {
                                    lineup.retain(|entry| !members.contains(entry));
                                } else if lineup.len() < ChatLineup::LIMIT && !lineup.contains(&id)
                                {
                                    lineup.push(id.clone());
                                }
                            },
                            cx,
                        );
                    })),
            )
    }
    pub(super) fn portable_controls(
        &self,
        role: SetupRole,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let catalog = self.chooser.catalog.as_ref();
        let pair = self.draft.backend_profiles();
        let auto = self.default_control(role, None, "Auto".into(), cx);
        let mut section = div().flex().flex_col().gap_1();
        if role == SetupRole::Chat {
            let current = shared(&self.draft, role).map_or_else(
                || format!("{} · Auto", pair.active.label()),
                |id| format!("Pinned: {}", name(catalog, role, id)),
            );
            section = section.child(
                inventory_row()
                    .child(div().flex_1().min_w_0().child(current))
                    .when(shared(&self.draft, role).is_some(), |row| row.child(auto)),
            );
        } else {
            section = section.child(auto);
            if let Some(id) = shared(&self.draft, role) {
                section = section.child(format!("Shared: {}", name(catalog, role, id)));
            }
        }
        for mode in [Performance, PowerSaver] {
            if role == SetupRole::Chat && mode != pair.active {
                continue;
            }
            let profile = pair.get(mode);
            for slot in slots(role) {
                let Some(pin) = profile.legacy_model(slot) else {
                    continue;
                };
                let key = format!("release-{mode:?}-{slot:?}");
                let message = format!(
                    "{} · {slot:?} pinned to {pin}. Conflicting pins can block selection.",
                    mode.label()
                );
                let release = Button::new(key.clone())
                    .label("Release exact pin")
                    .accessibility_label(format!("Release {} {slot:?} pin {pin}", mode.label()))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.edit_portable(|p| p.get_mut(mode).release_legacy_model(slot), cx);
                    }));
                let mut row = div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(message)
                    .child(div().debug_selector(move || key.clone()).child(release));
                if let Some(id) = catalog.and_then(|c| c.logical_id_for(capability(role), pin))
                    && shared(&self.draft, role).is_none_or(|saved| saved == &id)
                {
                    let label = format!("Use {}", name(catalog, role, &id));
                    let pin = pin.to_owned();
                    let promote = Button::new(format!("promote-{mode:?}-{slot:?}"))
                        .label(label)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let mut next = view.draft.backend_profiles();
                            let Some(c) = view.chooser.catalog.as_ref() else {
                                return;
                            };
                            if next.get(mode).legacy_model(slot) != Some(&pin)
                                || c.logical_id_for(capability(role), &pin).as_ref() != Some(&id)
                            {
                                view.set_error(
                                    "Registration changed. Recheck before converting.".into(),
                                    cx,
                                );
                                return;
                            }
                            if let Err(error) = next.promote_legacy_model(mode, slot, c) {
                                view.set_error(error.to_string(), cx);
                                return;
                            }
                            view.edit_portable(|p| *p = next, cx);
                        }));
                    row = row.child(
                        div()
                            .debug_selector(move || format!("promote-{mode:?}-{slot:?}"))
                            .child(promote),
                    );
                }
                section = section.child(row);
            }
            if role == SetupRole::Chat {
                if profile.chat.preferred_device != ChatDevice::Auto {
                    section = section.child(
                        Button::new(format!("device-{mode:?}"))
                            .label(format!(
                                "{}: release {:?} constraint",
                                mode.label(),
                                profile.chat.preferred_device
                            ))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                let mut pair = view.draft.backend_profiles();
                                if let Err(e) = pair.get_mut(mode).chat.release_device() {
                                    view.set_error(e.to_string(), cx);
                                    return;
                                }
                                view.edit_portable(|p| *p = pair, cx);
                            })),
                    );
                }
                if let Some(pin) = &profile.chat.remote_chat {
                    let release = Button::new(format!("local-{mode:?}"))
                        .label(format!(
                            "{}: release remote override {}",
                            mode.label(),
                            pin.model
                        ))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.chooser.remote_applied.retain(|(m, _)| *m != mode);
                            view.edit_portable(|p| p.get_mut(mode).chat.remote_chat = None, cx);
                        }));
                    section = section.child(
                        div()
                            .debug_selector(move || format!("local-{mode:?}"))
                            .child(release),
                    );
                }
            }
        }
        if role != SetupRole::Chat && shared(&self.draft, role).is_some() {
            let lane = match role {
                SetupRole::StandardEmbedding => Some(EmbeddingTarget::Standard),
                SetupRole::HighQualityEmbedding => Some(EmbeddingTarget::HighQuality),
                _ => None,
            };
            let proposal = catalog.and_then(|c| configured_registration(c, &self.draft, lane));
            if let Some((target, backend)) = proposal {
                let details = format!(
                    "Management preview: {} · {} / {} · {:?}. Activation also checks the stored index.",
                    target.model, backend.recipe, backend.backend, target.target
                );
                section = section
                    .child(details)
                    .children(catalog.and_then(|c| pending_artifact(c, &target.model)));
            } else {
                section=section.child("No provisionable route. Check lane enablement, device, capacity, exact constraints and inventory.");
            }
        }
        section.into_any_element()
    }
    fn file_action(
        &self,
        role: SetupRole,
        key: &str,
        candidate: &LogicalCandidate<'_>,
        theme: &UiTheme,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let m = candidate.model;
        let control = self.service.as_ref().and_then(|service| {
            let catalog = self.chooser.catalog.as_ref()?;
            let target = SetupChatTarget::listed(catalog, &m.id).ok()?;
            if !m.downloaded
                && (m.checkpoint.is_empty()
                    || catalog.diagnostics.blocked_acquisitions.contains(&m.id))
            {
                return None;
            }
            let target = if role == SetupRole::Chat {
                if matches!(
                    u_forge_core::lemonade::chat_component_state(catalog, &m.id),
                    u_forge_core::lemonade::SetupComponentState::Conflict(_)
                ) {
                    return None;
                }
                CacheTarget::Chat(target)
            } else {
                CacheTarget::Registration(target, m.labels.clone())
            };
            Some(service.read(cx).cache_control(
                service,
                format!("artifact-{key}-{}", m.id),
                target,
                m.downloaded,
                theme,
            ))
        });
        track().child(control.unwrap_or_else(|| {
            div()
                .text_color(theme.colors.text_muted)
                .child(if m.downloaded {
                    "Downloaded"
                } else {
                    "Unavailable"
                })
                .into_any_element()
        }))
    }

    pub(super) fn portable_rows(
        &self,
        role: SetupRole,
        query: &str,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> (Vec<gpui::AnyElement>, bool) {
        let mut items = vec![];
        let Some(catalog) = &self.chooser.catalog else {
            return (items, false);
        };
        let picker = self.draft.chat_picker();
        let enabled = if role == SetupRole::Chat {
            picker.lineup.as_slice()
        } else {
            shared(&self.draft, role).map_or(&[][..], std::slice::from_ref)
        };
        for model in catalog.picker_models(capability(role), enabled) {
            let mut candidates: Vec<_> = model
                .candidates
                .iter()
                .filter(|candidate| {
                    capability(role) != Capability::Embedding
                        || self
                            .draft
                            .models
                            .is_high_quality_embedding(&candidate.model.id)
                            == (role == SetupRole::HighQualityEmbedding)
                })
                .collect();
            if candidates.is_empty()
                || !query.split_whitespace().all(|term| {
                    model.display_name.to_lowercase().contains(term)
                        || candidates
                            .iter()
                            .any(|file| file.model.id.to_lowercase().contains(term))
                })
            {
                continue;
            }
            let key = format!("{role:?}-{}", model.id.as_str());
            // A single group can have multiple independently saved backend
            // choices. Keep extra overrides beside their exact files.
            let mut scopes: Vec<_> = picker
                .lineup
                .iter()
                .chain(
                    picker
                        .chat
                        .iter()
                        .filter(|pin| !picker.lineup.contains(pin)),
                )
                .filter(|id| role == SetupRole::Chat && model.represents(id))
                .collect();
            scopes.sort_by_key(|id| **id != model.id);
            let (target, extra) = scopes
                .split_first()
                .map_or((&model.id, &[][..]), |(first, rest)| (*first, rest));
            // The policy preview describes this draft, not every hypothetical
            // choice. Only promote its exact match or an unambiguous single file.
            let primary = if !extra.is_empty() {
                None
            } else if candidates.len() == 1 {
                candidates.pop()
            } else {
                self.chooser
                    .profiles
                    .configured_target()
                    .filter(|_| role == SetupRole::Chat)
                    .and_then(|profile| candidates.iter().position(|c| c.model.id == profile.model))
                    .map(|index| candidates.remove(index))
            };
            let mut name = div()
                .debug_selector({
                    let key = key.clone();
                    move || format!("model-cell-{key}")
                })
                .min_w_0()
                .flex_1()
                .child(if role == SetupRole::Chat {
                    self.lineup_checkbox(&picker, &model, cx).into_any_element()
                } else {
                    self.default_control(
                        role,
                        Some(model.id.clone()),
                        model.display_name.to_owned(),
                        cx,
                    )
                });
            if let Some(file) = primary
                && (file.model.id != model.display_name || !candidates.is_empty())
            {
                name = name.child(
                    div()
                        .pl_6()
                        .text_size(theme.typography.caption)
                        .text_color(theme.colors.text_muted)
                        .child(file.model.id.clone()),
                );
            }
            if role == SetupRole::Chat
                && self.chooser.advanced_details
                && let Some(file) = primary
                && self
                    .service
                    .as_ref()
                    .is_some_and(|s| s.read(cx).recommended(&file.model.id))
            {
                name = name.child("Recommended · tools and reasoning");
            }
            let mut item = inventory_row().child(name);
            if role == SetupRole::Chat {
                item = item.child(self.backend_control(target.clone(), &picker, cx));
            }
            item = item.child(match primary {
                Some(file) => self.file_action(role, &key, file, theme, cx),
                None => track()
                    .text_color(theme.colors.text_muted)
                    .child(format!("{} files", candidates.len())),
            });
            let details = candidates.into_iter().map(|file| {
                inventory_row()
                    .child(
                        div()
                            .pl_6()
                            .flex_1()
                            .min_w_0()
                            .text_size(theme.typography.caption)
                            .text_color(theme.colors.text_muted)
                            .child(file.model.id.clone()),
                    )
                    .when_some(
                        extra
                            .iter()
                            .copied()
                            .find(|id| model.exact_file(id) == Some(file.model.id.as_str())),
                        |row, id| row.child(self.backend_control(id.clone(), &picker, cx)),
                    )
                    .child(self.file_action(role, &key, file, theme, cx))
            });
            let item = div()
                .flex_none()
                .flex()
                .flex_col()
                .when(
                    shared(&self.draft, role).is_some_and(|id| model.represents(id)),
                    |row| row.bg(theme.colors.selected),
                )
                .child(item)
                .children(details);
            items.push(item.into_any_element());
        }
        let any = !items.is_empty();
        (items, any)
    }
    pub(in crate::settings_view::chat_profiles) fn portable_lineup(
        &self,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let picker = self.draft.chat_picker();
        let ids = &picker.lineup;
        let title = format!("Chat lineup · {} of {}", ids.len(), ChatLineup::LIMIT);
        let mode = self.draft.chat.mode();
        let restore = Button::new("restore-chat-defaults")
            .small()
            .label("Restore defaults")
            .tooltip("Restore this profile’s six chat models and backends and clear its logical pin. Save to apply.")
            .disabled(picker == ChatPicker::factory(mode))
            .on_click(cx.listener(move |view, _, _, cx| {
                if view.draft.chat.mode() != mode { return; }
                if !view.chooser.restored.contains(&mode) {
                    view.chooser.restored.push(mode);
                }
                view.edit_portable(|pair| *pair.picker_mut(mode) = ChatPicker::factory(mode), cx);
            }));
        let mut section = div()
            .flex()
            .flex_col()
            .gap_1()
            .max_w(gpui::rems(34.))
            .child(
                inventory_row()
                    .child(div().flex_1().child(help_label(
                        "lineup-help",
                        title,
                        "Auto tries ready models in this order on each device.",
                    )))
                    .child(
                        div()
                            .debug_selector(|| "restore-chat-defaults".into())
                            .child(restore),
                    ),
            );
        for (i, id) in ids.iter().enumerate() {
            let label = name(self.chooser.catalog.as_ref(), SetupRole::Chat, id);
            let mut row = div()
                .flex()
                .items_center()
                .gap_1()
                .rounded_md()
                .hover(|row| row.bg(UiTheme::get(cx).colors.panel_surface))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(format!("{}. {label}", i + 1)),
                );
            for (action, icon, to) in [
                ("Up", Glyph::ArrowUp, i.checked_sub(1)),
                (
                    "Down",
                    Glyph::ArrowDown,
                    (i + 1 < ids.len()).then_some(i + 1),
                ),
                ("Remove", Glyph::Close, Some(i)),
            ] {
                let key = format!("favorite-{action}-{i}");
                let id = id.clone();
                row = row.child(
                    div()
                        .debug_selector({
                            let key = key.clone();
                            move || key.clone()
                        })
                        .child(
                            Button::new(key)
                                .small()
                                .ghost()
                                .icon(icon)
                                .tooltip(format!("{action}: {label}"))
                                .accessibility_label(format!("{action}: {label}"))
                                .disabled(to.is_none())
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.edit_portable(
                                        |p| {
                                            let lineup = &mut p.picker_mut(p.active).lineup;
                                            if lineup.get(i) != Some(&id) {
                                                return;
                                            }
                                            if let Some(to) = to.filter(|to| *to < lineup.len()) {
                                                if to == i {
                                                    lineup.remove(i);
                                                } else {
                                                    lineup.swap(i, to);
                                                }
                                            }
                                        },
                                        cx,
                                    )
                                })),
                        ),
                );
            }
            section = section.child(row);
        }
        if !self.draft.models.chat_lineup.ids().is_empty() {
            let convert = Button::new("promote-lineup")
                .label("Convert exact lineup")
                .on_click(cx.listener(move |view, _, _, cx| {
                    let Some(c) = view.chooser.catalog.as_ref() else {
                        view.set_error("Recheck inventory before converting.".into(), cx);
                        return;
                    };
                    let mut pair = view.draft.backend_profiles();
                    if let Err(error) = pair.promote_legacy_lineup(mode, c) {
                        view.set_error(error.to_string(), cx);
                        return;
                    }
                    view.edit_portable(|p| *p = pair, cx);
                }));
            let help = "This mode has an exact lineup. Profile favorites take precedence; clear them to restore it.";
            let release = Button::new("release-lineup")
                .label("Release exact lineup")
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.edit_portable(
                        |pair| {
                            // Preserve empty favorites instead of seeding factory tiers.
                            pair.picker_mut(mode);
                            pair.get_mut(mode).models.chat_lineup = ChatLineup::default();
                        },
                        cx,
                    );
                }));
            section = section
                .child(help)
                .child(div().flex().gap_2().child(convert).child(release));
        }
        section.into_any_element()
    }
}
