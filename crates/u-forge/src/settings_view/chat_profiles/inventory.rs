//! One selector for both ready and provisionable targets. A cache action has
//! its own hitbox and event path, and never constructs a selection.
use super::*;
use crate::setup_panel::CacheTarget;
use u_forge_core::{
    config::{BackendProfile, ExactSelection, ExecutionTarget},
    lemonade::{Capability, initial_setup_components, selector::retrieval::selection_targets},
};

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
                Button::new(id, if active { "Selected" } else { "Select" })
                    .selected(active)
                    .tooltip(tip)
                    .on_click(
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
        let auto = choice.is_none() && !legacy;
        let mut section = div().flex_none().flex().flex_col().gap_1().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child("Auto")
                .child(self.select_button(format!("{id}-auto"), role, None, auto, cx)),
        );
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
                section = section.child(
                    div()
                        .debug_selector({
                            let id = id.clone();
                            move || format!("{id}-missing")
                        })
                        .text_color(theme.colors.warning)
                        .child(format!(
                            "Unavailable · {:?} · {} — recheck or replace",
                            choice.target, choice.model
                        )),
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
        let mut list = div()
            .id(format!("{id}-inventory"))
            .debug_selector(move || format!("{id}-inventory"))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(theme.metrics.space_1))
            .max_h(theme.metrics.control_height * 6.)
            .overflow_y_scroll();
        let mut represented = Vec::new();
        for row in rows {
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
                } else if let Some(component) = initial_setup_components()
                    .into_iter()
                    .find(|c| c.matches_model_id(model))
                {
                    if !represented.contains(&component.role) {
                        cache_id = format!("cache-{:?}", component.role);
                        represented.push(component.role);
                    }
                    CacheTarget::Component(component, Some(row.registration.clone()))
                } else {
                    CacheTarget::Registration(row.registration.clone(), row.labels.clone())
                };
                service
                    .read(cx)
                    .cache_control(service, cache_id, target, row.downloaded, theme)
            });
            list = list.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().min_w_0().flex_1().truncate().child(if recommended {
                        format!("{} · recommended", row.label())
                    } else {
                        row.label()
                    }))
                    .child(self.select_button(
                        select_id,
                        role,
                        Some(row),
                        choice.as_ref() == Some(&row.choice),
                        cx,
                    ))
                    .children(cache),
            );
        }
        // Built-ins can be registered explicitly even when no eligible target
        // is reported. This is a cache action only, never a selectable route.
        if !chat && let Some(service) = &self.service {
            for candidate in [role, SetupRole::NpuEmbedding] {
                if candidate == SetupRole::NpuEmbedding && role != SetupRole::StandardEmbedding {
                    continue;
                }
                if !represented.contains(&candidate) {
                    list = list.child(
                        service
                            .read(cx)
                            .component_control(service, candidate, theme),
                    );
                }
            }
        }
        section.child(list).into_any_element()
    }
}
