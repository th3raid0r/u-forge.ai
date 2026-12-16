//! One selector for both ready and provisionable targets. A cache action has
//! its own hitbox and event path, and never constructs a selection.
use super::*;
use gpui::component::scroll::{Scrollbar, ScrollbarMode};
mod portable;
use crate::setup_panel::CacheTarget;
use u_forge_core::{
    config::{BackendProfile, ExactSelection, ExecutionTarget},
    lemonade::{Capability, initial_setup_components},
};

pub(super) struct Inventory {
    role: SetupRole,
    filter: gpui::Entity<TextFieldView>,
    scroll: gpui::ScrollHandle,
    _changed: Subscription,
}

impl Inventory {
    pub(super) fn new(role: SetupRole, cx: &mut Context<SettingsView>) -> Self {
        let filter = cx.new(|cx| TextFieldView::new(false, "Model or file name", cx));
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
            .pr(Scrollbar::width())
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

impl SettingsView {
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
        pair.get_mut(mode).chat.remote_chat = Some(route.pin().clone());
        self.chooser.remote_applied.retain(|(m, _)| *m != mode);
        if baseline.chat.remote_chat.as_ref() != Some(route.pin()) {
            self.chooser.remote_applied.push((mode, route.clone()));
        }
        self.draft = pair.project(&self.draft);
        self.rebuild_chat_choices();
        self.mark_dirty(cx);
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
        let mut section = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .border_1()
            .border_color(theme.colors.border)
            .rounded_md()
            .bg(theme.colors.panel_surface)
            .p(px(theme.metrics.space_2));
        if legacy {
            let current = profile.chat.legacy_auto_pin().map_or_else(
                || format!("{:?} only", profile.chat.preferred_device),
                |model| format!("{model} · automatic device"),
            );
            section = section.child(format!("Imported: {current}"));
        }
        let logical = portable::shared(&self.draft, role);
        if let Some(target) = choice
            .as_ref()
            .map(|c| format!("{:?} · {}", c.target, c.model))
            .or_else(|| logical.map(|id| id.as_str().to_string()))
        {
            let listed = self.chooser.catalog.as_ref().is_some_and(|catalog| {
                if let Some(choice) = &choice {
                    u_forge_core::lemonade::selector::retrieval::selection_targets(
                        catalog,
                        &self.draft,
                        portable::capability(role),
                    )
                    .contains(choice)
                } else {
                    catalog
                        .logical_model(portable::capability(role), &target)
                        .is_some()
                }
            });
            if self.chooser.refreshing || self.chat_choices().is_none() || !listed {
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
            if choice
                .as_ref()
                .is_some_and(|c| c.target == ExecutionTarget::Gpu)
                && self.draft.chat.mode() == PowerSaver
            {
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
        let scrollbar = Scrollbar::vertical(&inventory.scroll)
            .id(format!("{id}-scrollbar"))
            .mode(ScrollbarMode::Always);
        section = section.child(inventory.controls(&id, cx));
        let query = inventory.filter.read(cx).value(cx).to_lowercase();
        let matches = |label: &str, recipe: &str, backend: &str| {
            if query.is_empty() {
                return true;
            }
            let text = format!("{label} {recipe} {backend}").to_lowercase();
            query.split_whitespace().all(|term| text.contains(term))
        };
        section = section.child(self.portable_controls(role, cx));
        let (items, mut any_matches) = self.portable_rows(role, &query, theme, cx);
        if any_matches {
            section = section.child(portable::headings(role, theme));
        }
        list = list.children(items);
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
        if self.chooser.advanced_details
            && !chat
            && let Some(service) = &self.service
        {
            for candidate in [role, SetupRole::NpuEmbedding] {
                if candidate == SetupRole::NpuEmbedding && role != SetupRole::StandardEmbedding {
                    continue;
                }
                if initial_setup_components().iter().any(|c| {
                    c.role == candidate
                        && matches(c.model_id, c.recipe.unwrap_or_default(), "")
                        && !self.chooser.catalog.as_ref().is_some_and(|catalog| {
                            catalog.models.iter().any(|m| c.matches_model_id(&m.id))
                        })
                }) {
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
            .child(div().relative().flex_none().child(list).child(scrollbar))
            .into_any_element()
    }
}
