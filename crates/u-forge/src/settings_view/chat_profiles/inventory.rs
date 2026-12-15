//! One selector for both ready and provisionable targets. A cache action has
//! its own hitbox and event path, and never constructs a selection.
use super::*;
mod portable;
use crate::setup_panel::CacheTarget;
use u_forge_core::{
    config::{BackendProfile, ExactSelection, ExecutionTarget},
    lemonade::{Capability, initial_setup_components, selector::retrieval::selection_targets},
};

pub(super) struct Inventory {
    role: SetupRole,
    filter: gpui::Entity<TextFieldView>,
    scroll: gpui::ScrollHandle,
    _changed: Subscription,
}

impl Inventory {
    pub(super) fn new(role: SetupRole, cx: &mut Context<SettingsView>) -> Self {
        let filter = cx.new(|cx| TextFieldView::new(false, "Model, device or backend", cx));
        let scroll = gpui::ScrollHandle::new();
        let handle = scroll.clone();
        let changed = cx.subscribe(&filter, move |_, _, _: &TextChanged, cx| {
            handle.set_offset(Default::default());
            cx.notify();
        });
        Self {
            role,
            filter,
            scroll,
            _changed: changed,
        }
    }

    pub(super) fn reset_scroll(&self) {
        self.scroll.set_offset(Default::default());
    }
    fn scroll_by(handle: &gpui::ScrollHandle, delta: gpui::Pixels, cx: &mut Context<SettingsView>) {
        let offset = handle.offset();
        let next = (offset.y + delta).clamp(-handle.max_offset().y, px(0.));
        if next != offset.y {
            handle.set_offset(gpui::point(offset.x, next));
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn list(
        &self,
        id: &str,
        theme: &UiTheme,
        cx: &mut Context<SettingsView>,
    ) -> impl ParentElement + IntoElement + use<> {
        let handle = self.scroll.clone();
        div()
            .id(format!("{id}-inventory"))
            .debug_selector({
                let id = id.to_owned();
                move || format!("{id}-inventory")
            })
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(theme.metrics.space_1))
            .pr(px(theme.metrics.space_2))
            .max_h(theme.metrics.control_height * 6.)
            // GPUI's built-in wheel listener also scrolls every ancestor.
            // Keep its layout and clipping but consume only deltas we can use.
            .overflow_hidden()
            .track_scroll(&handle)
            .on_scroll(
                cx.listener(move |_, event: &gpui::ScrollEvent, window, cx| {
                    let delta = event.delta.pixel_delta(window.line_height()).y;
                    Self::scroll_by(&handle, delta, cx);
                }),
            )
    }

    fn controls(&self, id: &str, cx: &mut Context<SettingsView>) -> impl IntoElement + use<> {
        let page = self.scroll.clone();
        let filter = self.filter.clone();
        let handle = self.scroll.clone();
        div()
            .flex()
            .items_center()
            .gap_2()
            .on_key_down(cx.listener(move |_, event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.modifiers != gpui::Modifiers::none() {
                    return;
                }
                let height = page.bounds().size.height;
                match event.keystroke.key.as_str() {
                    "pageup" => Self::scroll_by(&page, height, cx),
                    "pagedown" => Self::scroll_by(&page, -height, cx),
                    _ => (),
                }
            }))
            .child("Filter")
            .child(
                div()
                    .debug_selector({
                        let id = id.to_owned();
                        move || format!("{id}-filter")
                    })
                    .min_w_0()
                    .flex_1()
                    .child(filter.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .debug_selector({
                        let id = id.to_owned();
                        move || format!("{id}-clear")
                    })
                    .child(
                        Button::new(format!("{id}-clear"))
                            .label("Clear")
                            .disabled(filter.read(cx).value(cx).is_empty())
                            .on_click(cx.listener(move |_, _, window, cx| {
                                filter.update(cx, |field, cx| field.set_content("", cx));
                                window.focus(&filter.focus_handle(cx), cx);
                                handle.set_offset(Default::default());
                                cx.notify();
                            })),
                    ),
            )
    }

    // Read the layout from this frame, including changes due to filtering.
    fn indicator(&self, theme: &UiTheme) -> impl IntoElement + use<> {
        let handle = self.scroll.clone();
        let color = theme.colors.text_muted;
        let track = theme.colors.border_subtle;
        gpui::canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let max = handle.max_offset().y;
                if max > px(0.) {
                    let height = bounds.size.height;
                    let thumb = (height * (height / (height + max)))
                        .max(bounds.size.width * 2.)
                        .min(height);
                    let mut bar = bounds;
                    bar.origin.y += (height - thumb) * (-handle.offset().y / max);
                    bar.size.height = thumb;
                    window.paint_quad(gpui::fill(bounds, track));
                    window.paint_quad(gpui::fill(bar, color));
                }
            },
        )
        .absolute()
        .right_0()
        .top_0()
        .h_full()
        .w(px(theme.metrics.space_1))
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Row {
    role: SetupRole,
    choice: ExactSelection,
    registration: SetupChatTarget,
    labels: std::collections::HashSet<String>,
    downloaded: bool,
    ready_chat: Option<ChatProfile>,
}

impl Row {
    pub(super) fn matches(&self, other: &Self) -> bool {
        self.role == other.role
            && self.choice == other.choice
            && self.registration == other.registration
            && self.labels == other.labels
            && self
                .ready_chat
                .as_ref()
                .is_none_or(|ready| other.ready_chat.as_ref() == Some(ready))
    }

    fn label(&self) -> String {
        let device = match self.choice.target {
            ExecutionTarget::Cpu => "CPU",
            ExecutionTarget::Npu => "NPU",
            ExecutionTarget::Gpu if self.registration.recipe == "gufo" => "GPU + XDNA NPU",
            ExecutionTarget::Gpu => "GPU",
        };
        format!("{device} · {}", self.choice.model)
    }
}

pub(super) fn rows(
    catalog: &LemonadeServerCatalog,
    config: &AppConfig,
    profiles: &ChatProfiles,
) -> Vec<Row> {
    let mut rows = Vec::new();
    for capability in [
        Capability::TextGeneration,
        Capability::Embedding,
        Capability::Reranking,
    ] {
        for choice in selection_targets(catalog, config, capability) {
            let role = match capability {
                Capability::TextGeneration => SetupRole::Chat,
                Capability::Reranking => SetupRole::Reranking,
                _ if config
                    .models
                    .high_quality_embedding_models
                    .contains(&choice.model) =>
                {
                    SetupRole::HighQualityEmbedding
                }
                _ => SetupRole::StandardEmbedding,
            };
            let Ok(registration) = SetupChatTarget::capture(catalog, &choice.model) else {
                continue;
            };
            let Some(model) = catalog.models.iter().find(|m| m.id == choice.model) else {
                continue;
            };
            let ready_chat = profiles
                .choices()
                .iter()
                .find(|p| {
                    role == SetupRole::Chat
                        && p.model == choice.model
                        && matches!(
                            (p.device(), choice.target),
                            (ChatDevice::Gpu, ExecutionTarget::Gpu)
                                | (ChatDevice::Cpu, ExecutionTarget::Cpu)
                                | (ChatDevice::Npu, ExecutionTarget::Npu)
                        )
                })
                .cloned();
            rows.push(Row {
                role,
                choice,
                registration,
                labels: model.labels.clone(),
                downloaded: model.downloaded,
                ready_chat,
            });
        }
    }
    rows.sort_by_key(|r| {
        (
            !r.downloaded,
            r.ready_chat
                .as_ref()
                .and_then(|p| profiles.choices().iter().position(|q| p == q))
                .unwrap_or(usize::MAX),
        )
    });
    rows
}

fn selected(profile: &BackendProfile, role: SetupRole) -> Option<ExactSelection> {
    match role {
        SetupRole::Chat => profile.chat.selection(),
        SetupRole::StandardEmbedding => profile.selections.standard.clone(),
        SetupRole::HighQualityEmbedding => profile.selections.high_quality.clone(),
        SetupRole::Reranking => profile.selections.reranking.clone(),
        SetupRole::NpuEmbedding => unreachable!("part of standard"),
    }
}

fn select(
    profile: &mut BackendProfile,
    baseline: &BackendProfile,
    role: SetupRole,
    choice: Option<ExactSelection>,
) {
    // The lane stores Auto's preference (or a disable veto). Exact intent
    // overrides it at resolution time only, even across Save and reopen.
    match role {
        SetupRole::Chat => {
            // The single picker replaces the active pin, not the other devices'
            // imported preferences. Rebuild only model slots from this mode's
            // saved baseline so transient choices never become Auto hints.
            let saved = &baseline.chat;
            let chat = &mut profile.chat;
            for (device, slot, original) in [
                (ChatDevice::Cpu, &mut chat.cpu, &saved.cpu),
                (ChatDevice::Gpu, &mut chat.gpu, &saved.gpu),
                (ChatDevice::Npu, &mut chat.npu, &saved.npu),
            ] {
                slot.model = if saved.preferred_device == device {
                    None
                } else {
                    original.model.clone()
                };
            }
            chat.preferred_device = ChatDevice::Auto;
            chat.select(choice);
        }
        SetupRole::StandardEmbedding => profile.selections.standard = choice,
        SetupRole::HighQualityEmbedding => profile.selections.high_quality = choice,
        SetupRole::Reranking => profile.selections.reranking = choice,
        SetupRole::NpuEmbedding => unreachable!("part of standard"),
    }
}

impl SettingsView {
    fn choose(
        &mut self,
        mode: ManualRoutingPreference,
        role: SetupRole,
        row: Option<&Row>,
        cx: &mut Context<Self>,
    ) {
        if self.draft.chat.mode() != mode || row.is_some_and(|r| !self.chooser.rows.contains(r)) {
            self.set_error(
                "Choices changed. Refresh and review before applying.".into(),
                cx,
            );
            return;
        }
        let mut pair = self.draft.backend_profiles();
        let choice = row.map(|r| r.choice.clone());
        let baseline = self.chooser.baseline.get(mode);
        select(pair.get_mut(mode), baseline, role, choice.clone());
        if role == SetupRole::Chat {
            self.chooser.remote_applied.retain(|(m, _)| *m != mode);
        }
        self.chooser
            .applied
            .retain(|(m, r)| *m != mode || r.role != role);
        if let Some(row) = row
            && selected(baseline, role) != choice
        {
            self.chooser.applied.push((mode, row.clone()));
        }
        if pair != self.draft.backend_profiles()
            || row.is_some() && !self.chooser.applied.is_empty()
        {
            self.draft = pair.project(&self.draft);
            self.rebuild_chat_choices();
            self.mark_dirty(cx);
        }
    }

    fn choose_remote(
        &mut self,
        mode: ManualRoutingPreference,
        route: &RemoteRoute,
        cx: &mut Context<Self>,
    ) {
        if self.draft.chat.mode() != mode
            || self.draft.chat.local_models_only
            || self.chooser.refreshing
            || !self
                .chooser
                .catalog
                .as_ref()
                .is_some_and(|c| c.remote_chats.contains(route))
        {
            self.set_error(
                "Choices changed. Refresh and review before applying.".into(),
                cx,
            );
            return;
        }
        let mut pair = self.draft.backend_profiles();
        let baseline = self.chooser.baseline.get(mode);
        if self.chooser.exact_controls {
            select(pair.get_mut(mode), baseline, SetupRole::Chat, None);
            self.chooser
                .applied
                .retain(|(m, r)| *m != mode || r.role != SetupRole::Chat);
        }
        pair.get_mut(mode).chat.remote_chat = Some(route.pin().clone());
        self.chooser.remote_applied.retain(|(m, _)| *m != mode);
        if baseline.chat.remote_chat.as_ref() != Some(route.pin()) {
            self.chooser.remote_applied.push((mode, route.clone()));
        }
        self.draft = pair.project(&self.draft);
        self.rebuild_chat_choices();
        self.mark_dirty(cx);
    }

    fn select_button(
        &self,
        id: String,
        role: SetupRole,
        row: Option<&Row>,
        active: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let mode = self.draft.chat.mode();
        let row = row.cloned();
        let tip = row
            .as_ref()
            .map_or_else(|| "Clear override".to_owned(), Row::label);
        div()
            .flex_none()
            .debug_selector({
                let id = id.clone();
                move || id.clone()
            })
            .child(
                gpui::component::radio::Radio::new(id)
                    .accessibility_label(tip.clone())
                    .checked(active)
                    .tooltip(tip)
                    .on_change(
                        cx.listener(move |view, _, _, cx| {
                            view.choose(mode, role, row.as_ref(), cx)
                        }),
                    ),
            )
    }

    pub(in crate::settings_view) fn inventory(
        &self,
        role: SetupRole,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let profile = BackendProfile::capture(&self.draft);
        let choice = selected(&profile, role);
        let chat = role == SetupRole::Chat;
        let id = if chat {
            "chat".to_owned()
        } else {
            format!("{role:?}")
        };
        let legacy = chat
            && choice.is_none()
            && (profile.chat.legacy_auto_pin().is_some()
                || profile.chat.preferred_device != ChatDevice::Auto);
        let auto = choice.is_none() && !legacy && !(chat && profile.chat.remote_chat.is_some());
        let mut section = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .border_1()
            .border_color(theme.colors.border)
            .rounded_md()
            .bg(theme.colors.panel_surface)
            .p(px(theme.metrics.space_2))
            .when(self.chooser.exact_controls, |section| {
                section.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .rounded_sm()
                        .px_1()
                        .when(auto, |row| row.bg(theme.colors.selected))
                        .child("Auto")
                        .child(self.select_button(format!("{id}-auto"), role, None, auto, cx)),
                )
            });
        if legacy {
            let current = profile.chat.legacy_auto_pin().map_or_else(
                || format!("{:?} only", profile.chat.preferred_device),
                |model| format!("{model} · automatic device"),
            );
            section = section.child(format!("Imported: {current}"));
        }
        let rows: Vec<_> = self
            .chooser
            .rows
            .iter()
            .filter(|r| r.role == role)
            .collect();
        if let Some(choice) = &choice {
            if !rows.iter().any(|r| r.choice == *choice) {
                let target = format!("{:?} · {}", choice.target, choice.model);
                let (state, message, color) = if self.chooser.refreshing {
                    (
                        "checking",
                        format!("Checking · {target}…"),
                        theme.colors.text_muted,
                    )
                } else if self.chat_choices().is_none() {
                    (
                        "unknown",
                        format!("Not verified · {target} — recheck"),
                        theme.colors.text_muted,
                    )
                } else {
                    (
                        "missing",
                        format!("Unavailable · {target} — recheck or replace"),
                        theme.colors.warning,
                    )
                };
                section = section.child(
                    div()
                        .debug_selector({
                            let id = id.clone();
                            move || format!("{id}-{state}")
                        })
                        .text_color(color)
                        .child(message),
                );
            }
            if choice.target == ExecutionTarget::Gpu && self.draft.chat.mode() == PowerSaver {
                section = section.child(
                    div()
                        .debug_selector({
                            let id = id.clone();
                            move || format!("{id}-power-warning")
                        })
                        .text_color(theme.colors.warning)
                        .child("Explicit GPU use may increase power consumption."),
                );
            }
        }
        let inventory = self
            .chooser
            .inventories
            .iter()
            .find(|i| i.role == role)
            .expect("one inventory per capability");
        let mut list = inventory.list(&id, theme, cx);
        section = section.child(inventory.controls(&id, cx));
        let query = inventory.filter.read(cx).value(cx).to_lowercase();
        let matches = |label: &str, recipe: &str, backend: &str| {
            if query.is_empty() {
                return true;
            }
            let text = format!("{label} {recipe} {backend}").to_lowercase();
            query.split_whitespace().all(|term| text.contains(term))
        };
        let mut any_matches = false;
        let components = initial_setup_components();
        let mut represented = Vec::new();
        if !self.chooser.exact_controls {
            section = section.child(self.portable_controls(role, cx));
            let (items, matched) = self.portable_rows(role, &query, theme, cx);
            any_matches = matched;
            list = list.children(items);
        }
        for row in rows.into_iter().filter(|_| self.chooser.exact_controls) {
            let active = choice.as_ref() == Some(&row.choice)
                && !self.chooser.applied.iter().any(|(mode, prior)| {
                    *mode == self.draft.chat.mode() && prior.role == role && !prior.matches(row)
                });
            let label = row.label();
            let backend = row.ready_chat.as_ref().map_or("", ChatProfile::backend);
            let matched = matches(&label, &row.registration.recipe, backend);
            // A filtered-out built-in must not reappear as a cache-only fallback.
            let component = components
                .iter()
                .find(|c| !chat && c.matches_model_id(&row.choice.model));
            let first = component.is_some_and(|c| !represented.contains(&c.role));
            if first && let Some(component) = component {
                represented.push(component.role);
            }
            if !matched && !active {
                continue;
            }
            any_matches |= matched;
            let ready_index = row
                .ready_chat
                .as_ref()
                .and_then(|p| self.chooser.profiles.choices().iter().position(|q| q == p));
            let model = &row.choice.model;
            let recommended = chat
                && self
                    .service
                    .as_ref()
                    .is_some_and(|s| s.read(cx).recommended(model));
            let suffix = if !chat {
                format!("{role:?}-{:?}-{model}", row.choice.target)
            } else if row.choice.target == ExecutionTarget::Cpu {
                model.clone()
            } else {
                format!("{:?}-{model}", row.choice.target)
            };
            let select_id = ready_index
                .map_or_else(|| format!("select-{suffix}"), |i| format!("chat-model-{i}"));
            let mut cache_id = ready_index.map_or_else(
                || format!("cache-{suffix}"),
                |i| format!("cache-chat-model-{i}"),
            );
            let cache = self.service.as_ref().map(|service| {
                let target = if chat {
                    CacheTarget::Chat(row.registration.clone())
                } else if let Some(component) = component {
                    if first {
                        cache_id = format!("cache-{:?}", component.role);
                    }
                    CacheTarget::Component(component.clone(), Some(row.registration.clone()))
                } else {
                    CacheTarget::Registration(row.registration.clone(), row.labels.clone())
                };
                service
                    .read(cx)
                    .cache_control(service, cache_id, target, row.downloaded, theme)
            });
            let item = div()
                .rounded_sm()
                .px_1()
                .when(active, |row| row.bg(theme.colors.selected))
                .flex_none()
                .flex()
                .items_center()
                .gap_2()
                .child(div().min_w_0().flex_1().truncate().child(if recommended {
                    format!("{label} · recommended")
                } else {
                    label
                }))
                .child(self.select_button(select_id, role, Some(row), active, cx))
                .children(cache);
            if matched {
                list = list.child(item);
            } else {
                section = section.child(item);
            }
        }
        if chat
            && !profile.chat.local_models_only
            && let Some(catalog) = &self.chooser.catalog
        {
            for route in &catalog.remote_chats {
                let pin = route.pin();
                let active = profile.chat.remote_chat.as_ref() == Some(pin);
                let label = format!("Remote · {} · {}", pin.provider, pin.model);
                let matched = matches(&label, "cloud", &pin.provider);
                if !matched && !active {
                    continue;
                }
                any_matches |= matched;
                let mode = self.draft.chat.mode();
                let route = route.clone();
                let id = format!("remote-chat-{}", pin.model);
                let item = div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_1()
                    .when(active, |row| row.bg(theme.colors.selected))
                    .child(div().min_w_0().flex_1().truncate().child(label.clone()))
                    .child(
                        div()
                            .debug_selector({
                                let id = id.clone();
                                move || id.clone()
                            })
                            .child(
                                gpui::component::radio::Radio::new(id)
                                    .checked(active)
                                    .accessibility_label(label.clone())
                                    .tooltip(label)
                                    .on_change(cx.listener(move |view, _, _, cx| {
                                        view.choose_remote(mode, &route, cx)
                                    })),
                            ),
                    );
                if matched {
                    list = list.child(item);
                } else {
                    section = section.child(item);
                }
            }
        }
        // Built-ins can be registered explicitly even when no eligible target
        // is reported. This is a cache action only, never a selectable route.
        if self.chooser.exact_controls
            && !chat
            && let Some(service) = &self.service
        {
            for candidate in [role, SetupRole::NpuEmbedding] {
                if candidate == SetupRole::NpuEmbedding && role != SetupRole::StandardEmbedding {
                    continue;
                }
                if !represented.contains(&candidate)
                    && components.iter().any(|c| {
                        c.role == candidate && matches(c.model_id, c.recipe.unwrap_or_default(), "")
                    })
                {
                    any_matches = true;
                    list = list.child(
                        service
                            .read(cx)
                            .component_control(service, candidate, theme),
                    );
                }
            }
        }
        if !any_matches && !query.trim().is_empty() {
            section = section.child(
                div()
                    .debug_selector(move || format!("{id}-empty"))
                    .text_color(theme.colors.text_muted)
                    .child("No matches. Clear the filter to see all models."),
            );
        }
        section
            .child(
                div()
                    .relative()
                    .flex_none()
                    .child(list)
                    .child(inventory.indicator(theme)),
            )
            .into_any_element()
    }
}
