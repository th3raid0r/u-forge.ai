use gpui::component::{
    Disableable, Selectable,
    button::{Button, ButtonVariants},
    tooltip::Tooltip,
};
use gpui::{
    Anchor, Context, Focusable, MouseButton, MouseDownEvent, Render, SharedString, Window,
    anchored, canvas, deferred, div, prelude::*, px, relative, rgb, rgba,
};

use crate::actions::{
    ActionId, ActionTone, ContextActionId, ContextActionState, ContextScope, context_descriptors,
    descriptor,
};
use crate::editable::{TextFieldView, TextSubmit};
use crate::ui::components::{ContextMenu, LabelTone, MenuItem};
use crate::ui::icons::{Icon, IconName, IconSize};
use crate::ui::theme::UiTheme;

use u_forge_core::PropertyType;

use super::field_spec::SubTab;
use super::{
    CloseDirtyTabRequested, NodeEditorPanel, TabContextMenuState,
    field_spec::{COLUMN_W, EDGE_SECTION_HEADER_H},
};

impl Render for NodeEditorPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *UiTheme::get(cx);
        let panel_focused = self.focus.contains_focused(window, cx);
        let detail_tab_height = f32::from(theme.metrics.panel_header_height);
        let subtab_bar_height = f32::from(theme.metrics.control_height_small);
        let page_nav_height = f32::from(theme.metrics.control_height);
        let tab_context_menu = self.tab_context_menu.clone();
        // Measure panel size each frame so column layout adapts to window resizes.
        let entity_for_measure = cx.entity().clone();
        let measure_canvas = canvas(
            move |bounds, _window, cx| {
                entity_for_measure.update(cx, |this, cx| {
                    let changed = this.panel_size != bounds.size;
                    this.panel_size = bounds.size;
                    if changed {
                        cx.notify();
                    }
                });
            },
            |_bounds, (), _window, _cx| {
                // Measurement is prepared above; paint is intentionally empty.
            },
        )
        .w_full()
        .h_full()
        .absolute();

        let outer = div()
            .id("node-editor-panel")
            .relative()
            .flex()
            .flex_col()
            .w_full()
            .h_full()
            .min_h_0()
            .key_context("DetailsPanel")
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                    if this.tab_context_menu.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .overflow_hidden()
            .bg(rgb(0x1e1e2e))
            .border_b_1()
            .border_color(rgb(0x313244))
            .when(panel_focused, |panel| {
                panel.border_1().border_color(rgba(0xb4befeff))
            });

        if self.tabs.is_empty() {
            return outer
                .child(measure_canvas)
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_base()
                        .text_color(rgba(0x6c7086ff))
                        .child("Select a world item to view details"),
                );
        }

        let active_idx = self.active_tab.unwrap_or(0);

        // ── Tab bar ──────────────────────────────────────────────────────────
        let mut tab_bar = div()
            .id("editor-tab-bar")
            .flex()
            .flex_row()
            .flex_none()
            .h(theme.metrics.panel_header_height)
            .bg(rgb(0x181825))
            .border_b_1()
            .border_color(rgb(0x313244));
        let mut tab_strip = div()
            .id("editor-tab-strip")
            .flex()
            .flex_row()
            .min_w_0()
            .h_full()
            .overflow_x_scroll()
            .track_scroll(&self.tab_bar_scroll);
        tab_strip.style().flex_grow = Some(1.0);
        tab_strip.style().flex_shrink = Some(1.0);
        tab_strip.style().flex_basis = Some(relative(0.0).into());

        for (i, tab) in self.tabs.iter().enumerate() {
            let is_active = i == active_idx;
            let is_dirty = tab.dirty;
            let is_pinned = tab.pinned;
            let display_name = if tab.name.trim().is_empty() {
                format!("New {}", tab.object_type)
            } else {
                tab.name.clone()
            };
            let tab_name: SharedString = display_name.clone().into();
            let tab_tooltip: SharedString = format!(
                "{} — {}",
                display_name,
                if let Some(reason) = &tab.save_error {
                    reason.as_str()
                } else if is_dirty {
                    "unsaved changes"
                } else if is_pinned {
                    "kept open"
                } else {
                    "preview; may be replaced"
                }
            )
            .into();

            let accent_color = if tab.save_error.is_some() {
                theme.colors.danger
            } else if is_dirty {
                theme.colors.warning
            } else {
                rgb(0x89b4fa) // Catppuccin blue for clean
            };

            let mut tab_el = div()
                .id(("editor-tab", i))
                .flex()
                .flex_row()
                .items_center()
                .flex_none()
                .h_full()
                .px(px(8.0))
                .gap(px(4.0))
                .text_base()
                .cursor_pointer()
                .text_color(if is_active {
                    rgba(0xcdd6f4ff)
                } else {
                    rgba(0xa6adc8ff)
                })
                .bg(if is_active {
                    rgb(0x1e1e2e)
                } else {
                    rgb(0x181825)
                })
                .tooltip({
                    let text = tab_tooltip;
                    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
                })
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        let focus = cx.focus_handle();
                        focus.focus(window, cx);
                        this.tab_context_menu = Some(TabContextMenuState {
                            position: event.position,
                            index: i,
                            focus,
                        });
                        cx.notify();
                    }),
                );

            if is_active {
                tab_el = tab_el.border_b_2().border_color(accent_color);
            }

            // Pinned and preview tabs use distinct glyphs. The tooltip explains
            // the replacement behavior without spending tab width on labels.
            let pin_panel = cx.weak_entity();
            let pin_btn = Button::new(("tab-pin", i))
                .ghost()
                .icon(if is_pinned {
                    gpui::assets::IconName::PinOff
                } else {
                    gpui::assets::IconName::Pin
                })
                .tooltip(if is_pinned {
                    if is_dirty {
                        "Kept open while it has unsaved changes"
                    } else {
                        "Kept open — click to allow preview replacement"
                    }
                } else {
                    "Preview tab — click to keep it open"
                })
                .disabled(is_dirty)
                .selected(is_pinned)
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    pin_panel
                        .update(cx, |this, cx| {
                            if let Some(tab) = this.tabs.get_mut(i) {
                                tab.pinned = !tab.pinned;
                            }
                            cx.notify();
                        })
                        .ok();
                });

            // Tab name — click to activate
            let name_el = div()
                .id(("tab-name", i))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                        this.activate_tab(i, cx);
                    }),
                )
                .max_w(px(180.0))
                .truncate()
                .child(tab_name);

            // Close button
            let close_panel = cx.weak_entity();
            let close_btn = Button::new(("tab-close", i))
                .ghost()
                .icon(gpui::assets::IconName::X)
                .tooltip(if is_dirty {
                    "Close tab — unsaved changes will require confirmation".to_string()
                } else {
                    descriptor(ActionId::DetailsCloseTab).display_tooltip()
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    close_panel
                        .update(cx, |this, cx| {
                            if is_dirty {
                                cx.emit(CloseDirtyTabRequested(i));
                            } else {
                                this.close_tab(i, cx);
                                cx.notify();
                            }
                            this.focus.focus(window, cx);
                        })
                        .ok();
                });

            tab_el = tab_el.child(pin_btn).child(name_el);

            if tab.save_error.is_some() {
                tab_el = tab_el.child(div().text_color(accent_color).child("! Cannot save"));
            } else if is_dirty {
                tab_el = tab_el.child(
                    div()
                        .w(px(6.0))
                        .h(px(6.0))
                        .rounded(px(3.0))
                        .bg(accent_color),
                );
            }

            tab_el = tab_el.child(close_btn);

            tab_strip = tab_strip.child(tab_el);
        }
        let dirty = self.has_dirty_tabs();
        let active_dirty = self.tabs.get(active_idx).is_some_and(|tab| tab.dirty);
        let save_active_descriptor = descriptor(ActionId::SaveActiveItem);
        let save_active = Button::new("details-save-active")
            .ghost()
            .icon(gpui::assets::IconName::Save)
            .tooltip(save_active_descriptor.display_tooltip())
            .disabled(!active_dirty)
            .on_click(move |_, window, cx| {
                window.dispatch_action(save_active_descriptor.action(), cx)
            });
        let save_all_descriptor = descriptor(ActionId::SaveAllItems);
        let save_all = Button::new("details-save-all")
            .ghost()
            .icon(gpui::assets::IconName::SaveAll)
            .tooltip(save_all_descriptor.display_tooltip())
            .disabled(!dirty)
            .on_click(move |_, window, cx| {
                window.dispatch_action(save_all_descriptor.action(), cx)
            });
        tab_bar = tab_bar.child(tab_strip);
        tab_bar = tab_bar.child(save_active);
        tab_bar = tab_bar.child(save_all);

        // ── Form content for active tab ──────────────────────────────────────
        if active_idx >= self.tabs.len() {
            return outer.child(measure_canvas).child(tab_bar);
        }

        let tab = &self.tabs[active_idx];
        let outer = outer.child(measure_canvas).child(tab_bar);
        let (outer, detail_tab_height) = if let Some(reason) = &tab.save_error {
            let message: SharedString = format!("Cannot save: {reason}").into();
            let warning = div()
                .id("details-save-error")
                .flex_none()
                .h(theme.metrics.control_height_small)
                .px(px(8.0))
                .text_color(theme.colors.danger)
                .truncate()
                .tooltip({
                    let text = message.clone();
                    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
                })
                .child(message);
            (outer.child(warning), detail_tab_height + subtab_bar_height)
        } else {
            (outer, detail_tab_height)
        };
        let specs = tab.field_specs();
        let active_subtab = tab.active_subtab;

        // ── Sub-tab bar (Properties / Edges) ─────────────────────────────────
        let subtab_bar = {
            let props_active = active_subtab == SubTab::Properties;
            let edges_active = active_subtab == SubTab::Edges;

            let props_btn = div()
                .id("subtab-properties")
                .debug_selector(|| "subtab-properties".into())
                .flex()
                .items_center()
                .px(px(10.0))
                .h_full()
                .text_base()
                .cursor_pointer()
                .text_color(if props_active {
                    rgba(0xcdd6f4ff)
                } else {
                    rgba(0x6c7086ff)
                })
                .border_b_2()
                .border_color(if props_active {
                    rgb(0x89b4fa)
                } else {
                    rgb(0x00000000)
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                        if let Some(idx) = this.active_tab
                            && let Some(t) = this.tabs.get_mut(idx)
                        {
                            t.active_subtab = SubTab::Properties;
                        }
                        this.edge_node_dropdown = None;
                        cx.notify();
                    }),
                )
                .child("Properties");

            let edges_btn = div()
                .id("subtab-edges")
                .debug_selector(|| "subtab-edges".into())
                .flex()
                .items_center()
                .px(px(10.0))
                .h_full()
                .text_base()
                .cursor_pointer()
                .text_color(if edges_active {
                    rgba(0xcdd6f4ff)
                } else {
                    rgba(0x6c7086ff)
                })
                .border_b_2()
                .border_color(if edges_active {
                    rgb(0x89b4fa)
                } else {
                    rgb(0x00000000)
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                        if let Some(idx) = this.active_tab
                            && let Some(t) = this.tabs.get_mut(idx)
                        {
                            t.active_subtab = SubTab::Edges;
                        }
                        cx.notify();
                    }),
                )
                .child("Relationships");

            div()
                .id("subtab-bar")
                .flex()
                .flex_row()
                .flex_none()
                .h(theme.metrics.control_height_small)
                .bg(rgb(0x181825))
                .border_b_1()
                .border_color(rgb(0x313244))
                .child(props_btn)
                .child(edges_btn)
        };

        // Compute column/page layout using measured panel dimensions.
        let panel_w = f32::from(self.panel_size.width);
        let panel_h = f32::from(self.panel_size.height);
        let available_h =
            (panel_h - detail_tab_height - subtab_bar_height - page_nav_height).max(100.0);
        let max_cols = ((panel_w / COLUMN_W) as usize).max(1);

        // Greedy column fill to determine how many fields fit per page.
        let mut pages: Vec<Vec<Vec<usize>>> = Vec::new(); // pages[page][col][field_idx]
        let mut current_page: Vec<Vec<usize>> = vec![Vec::new()];
        let mut col_h = 0.0_f32;

        for (fi, spec) in specs.iter().enumerate() {
            let fh = spec.height(f32::from(theme.metrics.control_height));
            if col_h + fh > available_h && !current_page.last().unwrap().is_empty() {
                // Start a new column.
                if current_page.len() < max_cols {
                    current_page.push(Vec::new());
                    col_h = 0.0;
                } else {
                    // Start a new page.
                    pages.push(current_page);
                    current_page = vec![Vec::new()];
                    col_h = 0.0;
                }
            }
            current_page.last_mut().unwrap().push(fi);
            col_h += fh;
        }
        if !current_page.iter().all(|c| c.is_empty()) {
            pages.push(current_page);
        }

        let total_pages = pages.len();
        let current_page_idx = tab.current_page.min(total_pages.saturating_sub(1));
        let page_cols = pages.get(current_page_idx).cloned().unwrap_or_default();

        // Build the form columns.
        let mut columns_div = div()
            .id("form-columns")
            .flex()
            .flex_row()
            .gap(px(12.0))
            .p_3();
        columns_div.style().flex_grow = Some(1.0);
        columns_div.style().flex_shrink = Some(1.0);
        columns_div.style().flex_basis = Some(relative(0.).into());

        let dropdown_open = self.dropdown_open.clone();

        for (ci, col_fields) in page_cols.iter().enumerate() {
            let mut col = div()
                .id(("form-col", ci))
                .flex()
                .flex_col()
                .min_w(px(200.0))
                .gap(px(8.0));
            col.style().flex_grow = Some(1.0);
            col.style().flex_shrink = Some(1.0);
            col.style().flex_basis = Some(relative(0.).into());

            for &fi in col_fields {
                let spec = &specs[fi];
                let value = tab.edited_values.get(&spec.key);

                // Label
                let label_text = if spec.required {
                    format!("{} *", spec.label)
                } else {
                    spec.label.clone()
                };

                let label = div()
                    .text_base()
                    .text_color(rgba(0xa6adc8ff))
                    .child(label_text);

                // Widget
                let widget: gpui::AnyElement = match &spec.field_kind {
                    PropertyType::Boolean => {
                        let checked = value.and_then(|v| v.as_bool()).unwrap_or(false);
                        let key = spec.key.clone();
                        div()
                            .id(SharedString::from(format!("bool-{}", spec.key)))
                            .debug_selector(|| format!("bool-{}", spec.key))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .h(theme.metrics.control_height)
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                    if let Some(tab_idx) = this.active_tab
                                        && let Some(t) = this.tabs.get_mut(tab_idx)
                                    {
                                        let cur = t
                                            .edited_values
                                            .get(&key)
                                            .and_then(|v| v.as_bool())
                                            .unwrap_or(false);
                                        t.edited_values
                                            .insert(key.clone(), serde_json::Value::Bool(!cur));
                                        t.recompute_dirty();
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .w(px(16.0))
                                    .h(px(16.0))
                                    .rounded(px(3.0))
                                    .border_1()
                                    .border_color(rgb(0x45475a))
                                    .bg(if checked {
                                        rgb(0x89b4fa)
                                    } else {
                                        rgb(0x313244)
                                    })
                                    .when(checked, |el| {
                                        el.child(
                                            div().text_base().text_color(rgb(0x1e1e2e)).child("v"),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_base()
                                    .text_color(rgba(0xcdd6f4ff))
                                    .child(if checked { "true" } else { "false" }),
                            )
                            .into_any_element()
                    }
                    PropertyType::Enum(values) => {
                        let current_val: SharedString = value
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string()
                            .into();
                        let key = spec.key.clone();
                        let is_open = dropdown_open.as_deref() == Some(&spec.key);

                        let mut enum_div = div()
                            .id(SharedString::from(format!("enum-{}", spec.key)))
                            .flex()
                            .flex_col()
                            .w_full()
                            .relative();

                        // Current value button
                        let select_btn = div()
                            .id(SharedString::from(format!("enum-btn-{}", spec.key)))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .h(theme.metrics.control_height)
                            .px(px(6.0))
                            .bg(rgb(0x313244))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(rgb(0x45475a))
                            .text_base()
                            .text_color(rgba(0xcdd6f4ff))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener({
                                    let key = key.clone();
                                    move |this, _: &MouseDownEvent, _window, cx| {
                                        if this.dropdown_open.as_deref() == Some(&key) {
                                            this.dropdown_open = None;
                                        } else {
                                            this.dropdown_open = Some(key.clone());
                                        }
                                        cx.notify();
                                    }
                                }),
                            )
                            .child(current_val)
                            .child(div().text_base().text_color(rgba(0x6c7086ff)).child("v"));

                        enum_div = enum_div.child(select_btn);

                        // Dropdown overlay
                        if is_open {
                            let mut dropdown = div()
                                .id(SharedString::from(format!("enum-drop-{}", spec.key)))
                                .absolute()
                                .top(theme.metrics.control_height + px(2.0))
                                .left_0()
                                .w_full()
                                .bg(rgb(0x313244))
                                .border_1()
                                .border_color(rgb(0x45475a))
                                .rounded(px(4.0))
                                .overflow_y_scroll()
                                .max_h(px(150.0));

                            for val in values {
                                let val_str = val.clone();
                                let key_inner = key.clone();
                                let label: SharedString = val.clone().into();
                                dropdown = dropdown.child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "enum-opt-{}-{}",
                                            spec.key, val
                                        )))
                                        .flex()
                                        .items_center()
                                        .h(px(24.0))
                                        .px(px(6.0))
                                        .text_base()
                                        .text_color(rgba(0xcdd6f4ff))
                                        .cursor_pointer()
                                        .hover(|style| style.bg(rgba(0x45475a88)))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(
                                                move |this, _: &MouseDownEvent, _window, cx| {
                                                    if let Some(tab_idx) = this.active_tab
                                                        && let Some(t) = this.tabs.get_mut(tab_idx)
                                                    {
                                                        t.edited_values.insert(
                                                            key_inner.clone(),
                                                            serde_json::Value::String(
                                                                val_str.clone(),
                                                            ),
                                                        );
                                                        // Also update the text field if it exists
                                                        if let Some(tf) =
                                                            t.field_entities.get(&key_inner)
                                                        {
                                                            tf.update(cx, |tf, cx| {
                                                                tf.set_content(&val_str, cx);
                                                            });
                                                        }
                                                        t.recompute_dirty();
                                                    }
                                                    this.dropdown_open = None;
                                                    cx.notify();
                                                },
                                            ),
                                        )
                                        .child(label),
                                );
                            }

                            enum_div = enum_div.child(dropdown);
                        }

                        enum_div.into_any_element()
                    }
                    PropertyType::Array(_) => {
                        // Render array items as comma-separated tags with an add field.
                        let items: Vec<String> = value
                            .and_then(|v| v.as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str().map(String::from))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let key = spec.key.clone();

                        let mut array_div = div()
                            .id(SharedString::from(format!("arr-{}", spec.key)))
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(4.0))
                            .min_h(theme.metrics.control_height);

                        for (item_idx, item) in items.iter().enumerate() {
                            let item_label: SharedString = item.clone().into();
                            let key_rm = key.clone();
                            array_div = array_div.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "arr-item-{}-{}",
                                        spec.key, item_idx
                                    )))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(2.0))
                                    .px(px(6.0))
                                    .h(px(22.0))
                                    .bg(rgb(0x45475a))
                                    .rounded(px(3.0))
                                    .text_base()
                                    .text_color(rgba(0xcdd6f4ff))
                                    .child(item_label)
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "arr-rm-{}-{}",
                                                spec.key, item_idx
                                            )))
                                            .text_base()
                                            .text_color(rgba(0xf38ba8ff))
                                            .cursor_pointer()
                                            .tooltip(|window, cx| {
                                                Tooltip::new("Remove this list item")
                                                    .build(window, cx)
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(
                                                    move |this, _: &MouseDownEvent, _window, cx| {
                                                        if let Some(tab_idx) = this.active_tab
                                                            && let Some(t) =
                                                                this.tabs.get_mut(tab_idx)
                                                        {
                                                            if let Some(arr) = t
                                                                .edited_values
                                                                .get_mut(&key_rm)
                                                                .and_then(|v| v.as_array_mut())
                                                                && item_idx < arr.len()
                                                            {
                                                                arr.remove(item_idx);
                                                            }
                                                            t.recompute_dirty();
                                                        }
                                                        cx.notify();
                                                    },
                                                ),
                                            )
                                            .child(Icon::new(
                                                IconName::MinusCircle,
                                                IconSize::Small,
                                                rgba(0xf38ba8ff),
                                            )),
                                    ),
                            );
                        }

                        // Inline add: show text field if active for this key,
                        // otherwise show the "+" button.
                        let is_adding = self
                            .array_add_field
                            .as_ref()
                            .is_some_and(|(k, _, _)| k == &key);

                        if is_adding {
                            let (_, add_entity, _) = self.array_add_field.as_ref().unwrap();
                            array_div = array_div.child(
                                div()
                                    .id(SharedString::from(format!("arr-adding-{}", spec.key)))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(div().w(px(100.0)).child(add_entity.clone())),
                            );
                        } else {
                            let key_add = key.clone();
                            array_div = array_div.child(
                                div()
                                    .id(SharedString::from(format!("arr-add-{}", spec.key)))
                                    .debug_selector(|| format!("arr-add-{}", spec.key))
                                    .flex()
                                    .items_center()
                                    .px(px(6.0))
                                    .h(px(22.0))
                                    .bg(rgba(0x89b4fa33))
                                    .rounded(px(3.0))
                                    .text_base()
                                    .text_color(rgb(0x89b4fa))
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                            // Create an inline text field for adding a new item.
                                            let k = key_add.clone();
                                            let entity = cx.new(|cx| {
                                                TextFieldView::new(false, "new item", cx)
                                            });
                                            window.prevent_default();
                                            entity.read(cx).focus_handle(cx).focus(window, cx);
                                            // Subscribe: on Enter, commit the value.
                                            let sub = cx.subscribe(&entity, {
                                                move |this: &mut Self,
                                                          _tf,
                                                          _event: &TextSubmit,
                                                          cx| {
                                                        this.commit_array_add(cx);
                                                    }
                                            });
                                            this.array_add_field = Some((k, entity, sub));
                                            cx.notify();
                                        }),
                                    )
                                    .child(Icon::new(
                                        IconName::Plus,
                                        IconSize::Small,
                                        rgba(0x89b4faff),
                                    )),
                            );
                        }

                        array_div.into_any_element()
                    }
                    _ => {
                        // Text / Number — use the TextFieldView entity.
                        if let Some(entity) = tab.field_entities.get(&spec.key) {
                            div().child(entity.clone()).into_any_element()
                        } else {
                            // Fallback: display as static text.
                            let display: SharedString = value
                                .map(|v| match v {
                                    serde_json::Value::String(s) => s.clone(),
                                    other => other.to_string(),
                                })
                                .unwrap_or_default()
                                .into();
                            div()
                                .h(theme.metrics.control_height)
                                .px(px(6.0))
                                .bg(rgb(0x313244))
                                .rounded(px(4.0))
                                .text_base()
                                .text_color(rgba(0xcdd6f4ff))
                                .child(display)
                                .into_any_element()
                        }
                    }
                };

                let field_div = div()
                    .id(SharedString::from(format!("field-{}", spec.key)))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(label)
                    .child(widget);

                col = col.child(field_div);
            }

            columns_div = columns_div.child(col);
        }

        // ── Assemble content area based on active sub-tab ────────────────────

        let base = outer.child(subtab_bar);

        let root = if active_subtab == SubTab::Properties {
            // ── Properties sub-tab: scrollable form columns + page nav ────────
            let has_prev = current_page_idx > 0;
            let has_next = current_page_idx + 1 < total_pages;

            let mut form_area = div()
                .id("form-area")
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .min_h_0()
                .relative();
            form_area.style().flex_grow = Some(1.0);
            form_area.style().flex_shrink = Some(1.0);
            form_area.style().flex_basis = Some(relative(0.).into());

            form_area = form_area
                .children(self.relationship_fields(active_idx, cx))
                .child(columns_div);

            if has_prev {
                form_area = form_area.child(
                    div()
                        .id("page-prev")
                        .absolute()
                        .top(px(4.0))
                        .right(px(8.0))
                        .flex()
                        .items_center()
                        .px(px(8.0))
                        .h(px(24.0))
                        .bg(rgba(0x313244dd))
                        .rounded(px(4.0))
                        .text_base()
                        .text_color(rgba(0xcdd6f4ff))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                if let Some(tab_idx) = this.active_tab
                                    && let Some(t) = this.tabs.get_mut(tab_idx)
                                {
                                    t.current_page = t.current_page.saturating_sub(1);
                                }
                                cx.notify();
                            }),
                        )
                        .gap(px(4.0))
                        .child(Icon::new(
                            IconName::ChevronLeft,
                            IconSize::Small,
                            rgba(0xcdd6f4ff),
                        ))
                        .child("Previous"),
                );
            }

            if has_next {
                form_area = form_area.child(
                    div()
                        .id("page-next")
                        .absolute()
                        .bottom(px(4.0))
                        .right(px(8.0))
                        .flex()
                        .items_center()
                        .px(px(8.0))
                        .h(px(24.0))
                        .bg(rgba(0x313244dd))
                        .rounded(px(4.0))
                        .text_base()
                        .text_color(rgba(0xcdd6f4ff))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                if let Some(tab_idx) = this.active_tab
                                    && let Some(t) = this.tabs.get_mut(tab_idx)
                                {
                                    t.current_page += 1;
                                }
                                cx.notify();
                            }),
                        )
                        .gap(px(4.0))
                        .child("Next")
                        .child(Icon::new(
                            IconName::ChevronRight,
                            IconSize::Small,
                            rgba(0xcdd6f4ff),
                        )),
                );
            }

            base.child(form_area)
        } else {
            // ── Edges sub-tab: edge editor fills remaining height ─────────────
            let edges_section = self.render_edges_section(active_idx, true, cx);
            base.child(edges_section)
        };

        root.when_some(tab_context_menu, |root, menu| {
            let index = menu.index;
            let Some(tab) = self.tabs.get(index) else {
                return root;
            };
            let dirty = tab.dirty;
            let pinned = tab.pinned;
            let can_move_left = index > 0;
            let can_move_right = index + 1 < self.tabs.len();
            let action_state = ContextActionState {
                tab_dirty: dirty,
                can_move_tab_left: can_move_left,
                can_move_tab_right: can_move_right,
            };
            let mut menu_body = div().w(px(220.0));
            let mut previous_section = None;
            for action_descriptor in context_descriptors(ContextScope::DetailsTab) {
                if previous_section.is_some_and(|section| section != action_descriptor.section) {
                    menu_body = menu_body.child(div().h(px(1.0)).bg(rgb(0x45475a)));
                }
                let label = if action_descriptor.id == ContextActionId::ToggleTabPinned && pinned {
                    action_descriptor
                        .alternate_label
                        .unwrap_or(action_descriptor.label)
                } else {
                    action_descriptor.label
                };
                let action_id = action_descriptor.id;
                let action_entity = cx.entity().clone();
                let enabled = action_descriptor.is_enabled(&action_state);
                let mut item = MenuItem::new(action_descriptor.element_id, label)
                    .disabled(!enabled)
                    .tooltip(action_descriptor.tooltip)
                    .tone(match action_descriptor.tone {
                        ActionTone::Normal => LabelTone::Primary,
                        ActionTone::Danger => LabelTone::Danger,
                    });
                if enabled {
                    item = item.on_click(move |_event, window, cx| {
                        cx.stop_propagation();
                        action_entity.update(cx, |panel, cx| {
                            match action_id {
                                ContextActionId::ToggleTabPinned => {
                                    if let Some(tab) = panel.tabs.get_mut(index) {
                                        tab.pinned = !tab.pinned;
                                    }
                                    panel.tab_context_menu = None;
                                    cx.notify();
                                }
                                ContextActionId::MoveTabLeft => {
                                    panel.move_tab(index, index.saturating_sub(1), cx);
                                }
                                ContextActionId::MoveTabRight => {
                                    panel.move_tab(index, index + 1, cx);
                                }
                                ContextActionId::CloseTab => {
                                    panel.tab_context_menu = None;
                                    if dirty {
                                        cx.emit(CloseDirtyTabRequested(index));
                                    } else {
                                        panel.close_tab(index, cx);
                                        cx.notify();
                                    }
                                }
                                _ => unreachable!("Details menu contains only Details actions"),
                            }
                            panel.focus.focus(window, cx);
                        });
                    });
                }
                menu_body = menu_body.child(item);
                previous_section = Some(action_descriptor.section);
            }
            root.child(deferred(
                anchored()
                    .position(menu.position)
                    .anchor(Anchor::TopLeft)
                    .child(
                        ContextMenu::new("details-tab-context-menu", menu_body)
                            .focus_handle(menu.focus)
                            .return_focus(self.focus.clone())
                            .on_dismiss({
                                let entity = cx.entity().clone();
                                move |_window, cx| {
                                    entity.update(cx, |panel, cx| {
                                        panel.tab_context_menu = None;
                                        cx.notify();
                                    });
                                }
                            }),
                    ),
            ))
        })
    }
}

// ── Edge section rendering (split out for readability) ───────────────────────

impl NodeEditorPanel {
    /// Build the "EDGES" section.
    ///
    /// When `primary` is `true` (Edges sub-tab active), the section expands to
    /// fill the remaining panel height.
    fn render_edges_section(
        &mut self,
        active_idx: usize,
        primary: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = *UiTheme::get(cx);
        let edge_row_height = f32::from(theme.metrics.control_height);
        let tab = match self.tabs.get(active_idx) {
            Some(t) => t,
            None => return div().into_any_element(),
        };

        let edge_count = tab.edited_edges.len();
        let has_edges = edge_count > 0;

        // Gather the active dropdown state for rendering.
        let dd_edge_idx = self.edge_node_dropdown.as_ref().map(|dd| dd.edge_idx);

        // ── Section container ─────────────────────────────────────────────
        // `.relative()` makes this the positioned ancestor for the dropdown overlay.
        let mut section = div()
            .id("edges-section")
            .relative()
            .flex()
            .flex_col()
            .px_3()
            .pb_3()
            .gap(px(4.0));
        if primary {
            // Fill remaining panel height when shown as the primary content.
            section.style().flex_grow = Some(1.0);
            section.style().flex_shrink = Some(1.0);
            section.style().flex_basis = Some(relative(0.).into());
        }

        // Section header
        section = section.child(
            div()
                .id("edges-header")
                .flex()
                .items_center()
                .h(px(EDGE_SECTION_HEADER_H))
                .border_b_1()
                .border_color(rgb(0x313244))
                .text_base()
                .text_color(rgba(0xa6adc8ff))
                .child(format!(
                    "EDGES{}",
                    if has_edges {
                        format!(" ({})", edge_count)
                    } else {
                        String::new()
                    }
                )),
        );

        // ── Edge rows ─────────────────────────────────────────────────────
        for ei in 0..edge_count {
            let tab = &self.tabs[active_idx];
            let edge = &tab.edited_edges[ei];

            let snapshot = self.snapshot.read();
            if let Some(inverse) = tab.inverse_field(edge, &snapshot) {
                section = section.child(div().h(theme.metrics.control_height).child(inverse));
                continue;
            }
            let to_name = edge
                .to
                .and_then(|id| snapshot.id_to_idx.get(&id))
                .map_or(edge.to_name.as_str(), |i| snapshot.nodes[*i].name.as_str());
            // To button label
            let to_label: SharedString = if to_name.is_empty() {
                "Select node\u{2026}".into()
            } else {
                let name = if to_name.len() > 22 {
                    let mut s: String = to_name.chars().take(21).collect();
                    s.push('\u{2026}');
                    s
                } else {
                    to_name.to_owned()
                };
                name.into()
            };
            let to_has_value = edge.to.is_some();

            // Edge type text field
            let type_field = {
                let tab = &self.tabs[active_idx];
                if let Some(entity) = tab.edge_type_entities.get(ei) {
                    div()
                        .id(SharedString::from(format!("edge-type-{}", ei)))
                        .min_w(px(80.0))
                        .max_w(px(140.0))
                        .child(entity.clone())
                } else {
                    div()
                        .id(SharedString::from(format!("edge-type-{}", ei)))
                        .min_w(px(80.0))
                        .max_w(px(140.0))
                        .h(theme.metrics.control_height)
                        .bg(rgb(0x313244))
                        .rounded(px(4.0))
                }
            };

            // Arrow to target
            let arrow = div().flex().items_center().child(Icon::new(
                IconName::ArrowRight,
                IconSize::Small,
                rgba(0x6c7086ff),
            ));

            // "To" node selector button
            let to_btn = div()
                .id(SharedString::from(format!("edge-to-btn-{}", ei)))
                .flex()
                .items_center()
                .h(theme.metrics.control_height)
                .px(px(6.0))
                .bg(rgb(0x313244))
                .rounded(px(4.0))
                .border_1()
                .border_color(if dd_edge_idx == Some(ei) {
                    rgb(0x89b4fa)
                } else {
                    rgb(0x45475a)
                })
                .text_base()
                .text_color(if to_has_value {
                    rgba(0xcdd6f4ff)
                } else {
                    rgba(0x6c7086ff)
                })
                .cursor_pointer()
                .min_w(px(100.0))
                .max_w(px(160.0))
                .overflow_hidden()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        this.open_edge_dropdown(ei, true, window, cx);
                    }),
                )
                .child(to_label);

            // Delete button
            let delete_btn = div()
                .id(SharedString::from(format!("edge-del-{}", ei)))
                .debug_selector(|| format!("remove-edge-{ei}"))
                .flex()
                .items_center()
                .justify_center()
                .w(px(22.0))
                .h(px(22.0))
                .rounded(px(3.0))
                .cursor_pointer()
                .text_base()
                .text_color(rgba(0xf38ba8aa))
                .tooltip(|w, cx| Tooltip::new("Remove this relationship").build(w, cx))
                .hover(|style| style.bg(rgba(0xf38ba822)).text_color(rgba(0xf38ba8ff)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                        this.remove_edge_row(ei, cx);
                    }),
                )
                .child(Icon::new(
                    IconName::MinusCircle,
                    IconSize::Medium,
                    rgba(0xf38ba8ff),
                ));

            // Assemble the edge row — no dropdown inline; overlay is rendered
            // after the add button so it paints on top.
            let row = div()
                .id(SharedString::from(format!("edge-row-{}", ei)))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .h(theme.metrics.control_height)
                .child(type_field)
                .child(arrow)
                .child(to_btn)
                .child(delete_btn);

            section = section.child(row);
        }

        // ── "+ Add Relationship" button ──────────────────────────────────
        let mut add_btn = div()
            .id("edge-add-btn")
            .flex()
            .items_center()
            .gap(px(4.0))
            .h(theme.metrics.control_height)
            .px(px(8.0))
            .bg(rgba(0x89b4fa1a))
            .rounded(px(4.0))
            .text_base()
            .text_color(rgb(0x89b4fa))
            .cursor_pointer()
            .hover(|style: gpui::StyleRefinement| style.bg(rgba(0x89b4fa33)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                    this.add_edge_row(cx);
                }),
            )
            .child(Icon::new(
                IconName::Plus,
                IconSize::Medium,
                rgba(0x89b4faff),
            ))
            .child("Add Relationship");
        // Shrink to content width instead of stretching to fill the column.
        add_btn.style().align_self = Some(gpui::AlignItems::Start);
        section = section.child(add_btn);

        // ── Node-selector dropdown overlay ────────────────────────────────
        // Rendered last so it paints over all rows and the add button.
        // Positioned absolute within this section (which is `relative`).
        //
        // Y: bottom of row[ei] = header_h + (ei+1) * (row_h + gap)
        //    = header height + gap + ei*(row height+gap) + row height
        // X: align with section content edge (section has px_3 = 12px h-padding).
        if let Some(ref dd) = self.edge_node_dropdown {
            let ei = dd.edge_idx;
            let filter_lower = dd.filter_text.to_lowercase();
            let filter_entity = dd.filter_entity.clone();
            let highlighted = dd.highlighted_idx;

            let anchor_y =
                EDGE_SECTION_HEADER_H + 4.0 + ei as f32 * (edge_row_height + 4.0) + edge_row_height;

            let candidates = self.edge_candidates(&filter_lower);

            let mut dropdown_div = div()
                .id(SharedString::from(format!("edge-dd-overlay-{}", ei)))
                .absolute()
                .top(px(anchor_y))
                .left(px(12.0))
                .w(px(240.0))
                .max_h(px(220.0))
                .bg(rgb(0x1e1e2e))
                .border_1()
                .border_color(rgb(0x89b4fa))
                .rounded(px(4.0))
                .flex()
                .flex_col()
                .overflow_hidden();

            // Filter text field
            dropdown_div = dropdown_div.child(
                div()
                    .id(SharedString::from(format!("edge-dd-filter-overlay-{}", ei)))
                    .flex()
                    .flex_none()
                    .h(theme.metrics.control_height)
                    .px(px(4.0))
                    .border_b_1()
                    .border_color(rgb(0x313244))
                    .child(filter_entity),
            );

            // Scrollable candidate list
            let mut list = div()
                .id(SharedString::from(format!("edge-dd-list-overlay-{}", ei)))
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .min_h_0();
            list.style().flex_grow = Some(1.0);
            list.style().flex_shrink = Some(1.0);
            list.style().flex_basis = Some(relative(0.).into());

            if candidates.is_empty() {
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .h(px(24.0))
                        .px(px(6.0))
                        .text_base()
                        .text_color(rgba(0x6c7086ff))
                        .child("No matching nodes"),
                );
            } else {
                for (ci, (cand_id, cand_name, cand_type)) in candidates.iter().enumerate() {
                    let cand_id = *cand_id;
                    let cand_name_for_select = cand_name.clone();
                    let is_highlighted = ci == highlighted;

                    let display_name: SharedString = if cand_name.len() > 24 {
                        let mut s: String = cand_name.chars().take(23).collect();
                        s.push('\u{2026}');
                        s
                    } else {
                        cand_name.clone()
                    }
                    .into();

                    let type_badge: SharedString =
                        format!("{cand_type} · {:.8}", cand_id.to_string()).into();

                    let mut row_div = div()
                        .debug_selector(|| format!("candidate-{ci}"))
                        .id(SharedString::from(format!(
                            "edge-dd-opt-overlay-{}-{}",
                            ei, ci
                        )))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .h(px(26.0))
                        .px(px(6.0))
                        .text_base()
                        .text_color(rgba(0xcdd6f4ff))
                        .cursor_pointer()
                        .hover(|style: gpui::StyleRefinement| style.bg(rgba(0x45475a88)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                                this.select_edge_node(cand_id, cand_name_for_select.clone(), cx);
                            }),
                        )
                        .tooltip({
                            let text = format!("{cand_name} [{cand_id}]");
                            move |w, cx| Tooltip::new(text.clone()).build(w, cx)
                        })
                        .child(display_name)
                        .child(
                            div()
                                .text_base()
                                .text_color(rgba(0x6c7086aa))
                                .child(type_badge),
                        );

                    if is_highlighted {
                        row_div = row_div.bg(rgb(0x45475a));
                    }

                    list = list.child(row_div);
                }
            }

            dropdown_div = dropdown_div.child(list);
            section = section.child(dropdown_div);
        }

        section.into_any_element()
    }
}
