use gpui::component::{
    Disableable, Selectable, Sizable,
    button::{Button, ButtonVariants},
    scroll::ScrollableElement,
    tab::{Tab, TabBar},
    tooltip::Tooltip,
};
use gpui::{
    Context, Focusable, MouseButton, MouseDownEvent, Render, SharedString, Window, canvas, div,
    prelude::*, px, relative, rgb, rgba,
};

use crate::actions::{ActionId, ContextActionId, ContextActionState, ContextScope, descriptor};
use crate::editable::{TextFieldView, TextSubmit};
use crate::ui::icons::{Icon, IconName, IconSize};
use crate::ui::popup::{Popup, context_items};
use crate::ui::theme::UiTheme;

use u_forge_core::{ObjectId, PropertyType, schema::Visibility};

use super::field_spec::SubTab;
use super::{CloseDirtyTabRequested, NodeEditorPanel, field_spec::COLUMN_W};

impl Render for NodeEditorPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *UiTheme::get(cx);
        let panel_focused = self.focus.contains_focused(window, cx);
        let detail_tab_height = f32::from(theme.metrics.panel_header_height);
        let subtab_bar_height = f32::from(theme.metrics.control_height);
        let page_nav_height = f32::from(theme.metrics.control_height);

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
            .overflow_hidden()
            .bg(rgb(0x1e1e2e))
            // Reserve the focus border even while unfocused. At narrow widths
            // two pixels can rewrap a label and move the trigger between
            // mouse-down (focus) and mouse-up (open).
            .border_1()
            .border_color(if panel_focused {
                rgba(0xb4befeff)
            } else {
                rgb(0x313244)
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
                        .child("Select a universe item to view details"),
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
                .debug_selector(move || format!("details-tab-{i}"))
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
                        this.open_tab_menu(i, event.position, window, cx);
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
                    IconName::TabPinFilled
                } else {
                    IconName::TabPinOutline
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
            let name_el = Button::new(("tab-name", i))
                .ghost()
                .selected(is_active)
                .label(tab_name)
                .max_w(px(180.))
                .on_click(cx.listener(move |this, _, _, cx| this.activate_tab(i, cx)));

            // Close button
            let close_panel = cx.weak_entity();
            let close_btn = Button::new(("tab-close", i))
                .ghost()
                .icon(crate::assets::TAB_CLOSE)
                .accessibility_label(format!("Close {display_name}"))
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
        let active_target = self.focus.clone();
        let save_active_descriptor = descriptor(ActionId::SaveActiveItem);
        let save_active = Button::new("details-save-active")
            .ghost()
            .icon(IconName::FloppyDisc)
            .tooltip(save_active_descriptor.display_tooltip())
            .disabled(!active_dirty)
            .on_click(move |_, window, cx| {
                active_target.dispatch_action(save_active_descriptor.action().as_ref(), window, cx)
            });
        let all_target = self.focus.clone();
        let save_all_descriptor = descriptor(ActionId::SaveAllItems);
        let save_all = Button::new("details-save-all")
            .ghost()
            .icon(gpui::assets::IconName::SaveAll)
            .tooltip(save_all_descriptor.display_tooltip())
            .disabled(!dirty)
            .on_click(move |_, window, cx| {
                all_target.dispatch_action(save_all_descriptor.action().as_ref(), window, cx)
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
                .max_h(theme.metrics.control_height * 3.)
                .overflow_y_scroll()
                .px(px(8.0))
                .text_color(theme.colors.danger)
                .whitespace_normal()
                .tooltip({
                    let text = message.clone();
                    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
                })
                .child(
                    gpui::component::label::Label::new(message)
                        .w_full()
                        .whitespace_normal(),
                );
            (outer.child(warning), detail_tab_height + subtab_bar_height)
        } else {
            (outer, detail_tab_height)
        };
        let outer = outer.when_some(tab.relationship_notice.as_ref(), |outer, notice| {
            outer.child(
                gpui::component::label::Label::new(notice.clone())
                    .w_full()
                    .whitespace_normal(),
            )
        });
        if tab.relationship.is_some() {
            return outer.child(self.relationship_panel(active_idx, window, cx));
        }
        let active_subtab = tab.active_subtab;

        let saved = tab.baseline.original().is_some();
        let subtab_bar = div().flex_none().min_h(theme.metrics.control_height).child(
            TabBar::new("subtab-bar")
                .selected_index(active_subtab as usize)
                .children(
                    ["Properties", "Relationships"]
                        .map(|name| Tab::new().label(name).aria_label(name)),
                )
                .on_click(cx.listener(|this, index: &usize, _, cx| {
                    if let Some(i) = this.active_tab
                        && let Some(tab) = this.tabs.get_mut(i)
                    {
                        tab.active_subtab = match *index {
                            1 => SubTab::Edges,
                            _ => SubTab::Properties,
                        };
                    }
                    this.object_fields.clear();
                    this.enum_fields.clear();
                    cx.notify();
                })),
        );

        let incident = self.incident(active_idx);
        // Keep the page's scroll position while the item uses the full dock width.
        let property_scroll = window
            .use_keyed_state(
                format!("properties-scroll-{}-{}", tab.node_id, tab.current_page),
                cx,
                |_, _| gpui::ScrollHandle::new(),
            )
            .read(cx)
            .clone();
        if active_subtab == SubTab::Properties
            && let Some(collection) = tab.editing_collection()
        {
            let root = outer.child(subtab_bar).child(tab.render_items(
                collection,
                &incident,
                &self.snapshot,
                window,
                cx,
            ));
            return root.when_some(self.tab_context_menu.as_ref(), |root, menu| {
                root.child(menu.layer(window))
            });
        }
        let specs = tab.field_specs();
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

        let mut previous = std::mem::take(&mut self.enum_fields);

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

                let label_text = format!("{label_text} · {}", tab.visibility(&spec.key));
                let visibility = tab.visibility_control(&spec.key, cx);
                let show_list_scope = matches!(spec.field_kind, PropertyType::Array(_))
                    && tab
                        .baseline
                        .node
                        .visibility_overrides
                        .contains_key(&spec.key);
                let label = (!matches!(spec.field_kind, PropertyType::Boolean)).then(|| {
                    gpui::component::label::Label::new(label_text.clone())
                        .w_full()
                        .whitespace_normal()
                        .text_color(theme.colors.text_muted)
                });

                // Widget
                let widget: gpui::AnyElement = match &spec.field_kind {
                    PropertyType::Boolean => {
                        let checked = value.and_then(|v| v.as_bool()).unwrap_or(false);
                        let key = spec.key.clone();
                        gpui::component::checkbox::Checkbox::new(SharedString::from(format!(
                            "bool-{}",
                            spec.key
                        )))
                        .label(label_text)
                        .accessibility_label(spec.label.clone())
                        .checked(checked)
                        .on_change(cx.listener(move |this, checked: &bool, _, cx| {
                            if let Some(tab) = this.active_tab.and_then(|i| this.tabs.get_mut(i)) {
                                tab.edited_values
                                    .insert(key.clone(), serde_json::Value::Bool(*checked));
                                tab.recompute_dirty();
                                cx.notify();
                            }
                        }))
                        .into_any_element()
                    }
                    PropertyType::Enum(_) if active_subtab != SubTab::Properties => continue,
                    PropertyType::Enum(values) => {
                        use gpui::component::select::{Select, SelectEvent, SelectState};
                        let key = spec.key.clone();
                        let current = value.and_then(|v| v.as_str()).unwrap_or_default();
                        let (state, sub) = previous.remove(&key).unwrap_or_else(|| {
                            let selected = values
                                .iter()
                                .position(|v| v == current)
                                .map(|i| gpui::component::IndexPath::default().row(i));
                            let state =
                                cx.new(|cx| SelectState::new(values.clone(), selected, window, cx));
                            let field = key.clone();
                            let sub = cx.subscribe(&state, move |this, source, event, cx| {
                                if let SelectEvent::Confirm(Some(choice)) = event
                                    && this
                                        .enum_fields
                                        .get(&field)
                                        .is_some_and(|(s, _)| *s == source)
                                    && let Some(tab) =
                                        this.active_tab.and_then(|i| this.tabs.get_mut(i))
                                    && tab.active_subtab == SubTab::Properties
                                {
                                    tab.edited_values
                                        .insert(field.clone(), choice.clone().into());
                                    tab.recompute_dirty();
                                    cx.notify();
                                }
                            });
                            (state, sub)
                        });
                        let select = Select::new(&state)
                            .accessibility_label(spec.label.clone())
                            .placeholder(if current.is_empty() {
                                "Select…".to_string()
                            } else {
                                current.to_string()
                            });
                        self.enum_fields.insert(key, (state, sub));
                        select.into_any_element()
                    }
                    PropertyType::Array(kind) if tab.uses_item_form(&spec.key, kind) => tab
                        .render_items(&spec.key, &incident, &self.snapshot, window, cx)
                        .into_any_element(),
                    PropertyType::Array(kind) => {
                        let key = spec.key.clone();
                        let mut array_div = div()
                            .id(SharedString::from(format!("arr-{}", spec.key)))
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .gap(px(4.0));

                        let values = value.and_then(|v| v.as_array()).into_iter().flatten();
                        for (index, (entry, item)) in
                            values.zip(&tab.array_fields[&key]).enumerate()
                        {
                            let Some(item) = item else {
                                // Non-text entries still participate in whole-list visibility.
                                // Show the exact stored value without offering a string editor.
                                array_div = array_div.child(
                                    gpui::component::label::Label::new(entry.to_string())
                                        .w_full()
                                        .whitespace_normal(),
                                );
                                continue;
                            };
                            let key_rm = key.clone();
                            // Give Base the remaining width, never the intrinsic
                            // width of the value. The remove target doesn't shrink.
                            array_div = array_div.child(
                                div()
                                    .debug_selector(|| format!("row-{}-{index}", spec.key))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(div().flex_1().min_w_0().child(item.field.clone()))
                                    .child(
                                        Button::new(format!("arr-rm-{}-{index}", spec.key))
                                            .ghost()
                                            .xsmall()
                                            .icon(IconName::MinusCircle)
                                            .accessibility_label(format!(
                                                "Remove {} item {}",
                                                spec.key,
                                                index + 1
                                            ))
                                            .tooltip("Remove this list item")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.remove_array_item(&key_rm, index, cx);
                                            })),
                                    ),
                            );
                        }

                        // Inline add: show text field if active for this key,
                        // otherwise show the "+" button.
                        let is_adding = self
                            .array_add_field
                            .as_ref()
                            .is_some_and(|(k, _, _)| k == &key);

                        if matches!(
                            kind.as_ref(),
                            PropertyType::Object(_) | PropertyType::Array(_)
                        ) {
                            array_div = array_div.child("Read-only list");
                        } else if is_adding {
                            let (_, add_entity, _) = self.array_add_field.as_ref().unwrap();
                            array_div = array_div.child(
                                div()
                                    .id(SharedString::from(format!("arr-adding-{}", spec.key)))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(div().flex_1().min_w_0().child(add_entity.clone())),
                            );
                        } else {
                            let key_add = key.clone();
                            array_div = array_div.child(
                                Button::new(format!("arr-add-{}", spec.key))
                                    .xsmall()
                                    .icon(gpui::assets::IconName::Plus)
                                    .tooltip(format!("Add to {}", spec.key))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        // Create an inline text field for adding a new item.
                                        let k = key_add.clone();
                                        let entity =
                                            cx.new(|cx| TextFieldView::new(false, "new item", cx));
                                        window.prevent_default();
                                        entity.read(cx).focus_handle(cx).focus(window, cx);
                                        // Subscribe: on Enter, commit the value.
                                        let sub = cx.subscribe(&entity, {
                                            move |this: &mut Self, _tf, _event: &TextSubmit, cx| {
                                                this.commit_array_add(cx);
                                            }
                                        });
                                        this.array_add_field = Some((k, entity, sub));
                                        cx.notify();
                                    })),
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
                    .debug_selector(|| format!("field-{}", spec.key))
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .children(label.map(|label| div().flex_1().min_w_0().child(label)))
                            .children(visibility),
                    )
                    .when(show_list_scope, |field| {
                        field.child(
                            gpui::component::label::Label::new(
                                "Entire list, including future items",
                            )
                            .w_full()
                            .whitespace_normal()
                            .text_color(theme.colors.text_muted),
                        )
                    })
                    .child(widget);

                col = col.child(field_div);
            }
            // Keep the first page's field order and hit targets unchanged.
            if saved && current_page_idx == 0 && ci == 0 && active_subtab == SubTab::Properties {
                col = col.child(self.avatar_row(tab.node_id, &tab.object_type, cx));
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
                .track_scroll(&property_scroll)
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .min_h_0()
                .relative();
            form_area.style().flex_grow = Some(1.0);
            form_area.style().flex_shrink = Some(1.0);
            form_area.style().flex_basis = Some(relative(0.).into());

            form_area = form_area
                .children(tab.inactive_visibility_controls(cx))
                .children(self.relationship_fields(active_idx, window, cx))
                .child(columns_div)
                .vertical_scrollbar(&property_scroll);

            // Keep navigation outside the scrollable fields and their hit targets.
            let mut navigation = div().flex_none().flex().justify_end().gap_2().px_2();
            if has_prev {
                navigation = navigation.child(Button::new("page-prev").label("Previous").on_click(
                    cx.listener(move |this, _, _, cx| {
                        if let Some(tab_idx) = this.active_tab
                            && let Some(t) = this.tabs.get_mut(tab_idx)
                        {
                            t.current_page = t.current_page.saturating_sub(1);
                        }
                        cx.notify();
                    }),
                ));
            }

            if has_next {
                navigation = navigation.child(Button::new("page-next").label("Next").on_click(
                    cx.listener(move |this, _, _, cx| {
                        if let Some(tab_idx) = this.active_tab
                            && let Some(t) = this.tabs.get_mut(tab_idx)
                        {
                            t.current_page += 1;
                        }
                        cx.notify();
                    }),
                ));
            }

            base.child(form_area)
                .when(has_prev || has_next, |base| base.child(navigation))
        } else {
            // ── Edges sub-tab: edge editor fills remaining height ─────────────
            let edges_section = self.render_edges_section(active_idx, incident, window, cx);
            base.child(edges_section)
        };

        root.when_some(self.tab_context_menu.as_ref(), |root, menu| {
            root.child(menu.layer(window))
        })
    }
}

impl super::EditorTab {
    /// A cleared schema leaves choices dormant, even for absent values. Use
    /// the saved keys so a pending reset can be undone without discarding edits.
    fn inactive_visibility_controls(
        &self,
        cx: &mut Context<NodeEditorPanel>,
    ) -> Vec<gpui::AnyElement> {
        let Some(saved) = self.baseline.original() else {
            return Vec::new();
        };
        let node = saved.node();
        let schema = self
            .baseline
            .ontology()
            .object(&node.object_type, node.schema_name.as_deref());
        let mut rows = Vec::new();
        for (key, &choice) in &node.visibility_overrides {
            if schema
                .as_ref()
                .is_some_and(|s| s.definition.properties.contains_key(key))
            {
                continue;
            }
            let owner = node.id;
            let key = key.clone();
            let reset = self.baseline.node.visibility_overrides.contains_key(&key);
            let action = if reset { "Reset" } else { "Undo reset" };
            rows.push(
                div()
                    .flex_none()
                    .px_3()
                    .child(
                        gpui::component::label::Label::new(format!(
                            "{key} · {choice:?} (no active definition)"
                        ))
                        .w_full()
                        .whitespace_normal(),
                    )
                    .child(
                        Button::new(format!("inactive-visibility-{key}"))
                            .xsmall()
                            .label(action)
                            .accessibility_label(format!("{action} visibility for {key}"))
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.set_visibility(owner, &key, (!reset).then_some(choice), cx);
                            })),
                    )
                    .into_any_element(),
            );
        }
        rows
    }

    pub(super) fn visibility_control(
        &self,
        field: &str,
        cx: &mut Context<NodeEditorPanel>,
    ) -> Option<gpui::AnyElement> {
        use gpui::component::menu::PopupMenuItem;
        let node = &self.baseline.node;
        let schema = self
            .baseline
            .ontology()
            .object(&node.object_type, node.schema_name.as_deref())?;
        let property = schema.definition.properties.get(field)?;
        let list = matches!(property.property_type, PropertyType::Array(_));
        let current = node.visibility_overrides.get(field).copied();
        let owner = node.id;
        let key = field.to_owned();
        let scope = if list { "Entire list" } else { "Visibility" };
        let label = format!("{scope} for {field}: {}", self.visibility(field));
        let button = Button::new(format!("visibility-{field}"))
            .xsmall()
            .ghost()
            .label(if current.is_some() {
                "Local ▾"
            } else {
                "Schema ▾"
            })
            .accessibility_label(label.clone())
            .tooltip(format!(
                "{label}. Applies to this entity until reset, even if cleared."
            ))
            .on_click(
                cx.listener(move |panel, event: &gpui::ClickEvent, window, cx| {
                    let items = [
                        (None, "Use schema default"),
                        (
                            Some(Visibility::Public),
                            if list {
                                "Public · entire list"
                            } else {
                                "Public"
                            },
                        ),
                        (
                            Some(Visibility::Private),
                            if list {
                                "Private · entire list"
                            } else {
                                "Private"
                            },
                        ),
                    ]
                    .map(|(choice, title)| {
                        let key = key.clone();
                        PopupMenuItem::new(title)
                            .checked(choice == current)
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.set_visibility(owner, &key, choice, cx);
                            }))
                    });
                    panel.tab_context_menu = Some(Popup::open(
                        event.position(),
                        window.focused(cx).unwrap_or_else(|| panel.focus.clone()),
                        window,
                        cx,
                        |panel| &mut panel.tab_context_menu,
                        |menu| {
                            let menu = menu.accessibility_label(label.clone()).when(list, |menu| {
                                menu.item(
                                    PopupMenuItem::new("All current and future items")
                                        .disabled(true),
                                )
                                .separator()
                            });
                            items.into_iter().fold(menu, |menu, item| menu.item(item))
                        },
                    ));
                }),
            );
        Some(button.into_any_element())
    }
}

impl NodeEditorPanel {
    fn avatar_row(&self, id: ObjectId, kind: &str, cx: &mut Context<Self>) -> gpui::AnyElement {
        use crate::ui::graph_icon::paint_world_icon;
        use gpui::component::label::Label;

        let theme = *UiTheme::get(cx);
        let store = self.avatars.read(cx);
        let image = store.images.get(&id);
        let busy = store.busy;
        let error = store.error.filter(|(owner, _)| *owner == id);
        let side = theme.metrics.control_height * 1.25;
        let preview = if let Some(image) = image {
            gpui::img(image.clone())
                .size(side)
                .rounded_md()
                .into_any_element()
        } else {
            let snapshot = self.snapshot.read();
            let shape = snapshot.legend_icons.get(kind).cloned();
            let marker = snapshot.type_marker(kind);
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    paint_world_icon(window, bounds, marker, shape.as_deref());
                },
            )
            .size(side)
            .into_any_element()
        };
        let choose = Button::new("avatar-choose")
            .small()
            .label("Choose avatar…")
            .tooltip("PNG, JPEG or GIF (first frame) · Up to 16 MiB and 4096 × 4096")
            .disabled(busy)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.avatar_browse.choose(
                    crate::path_picker::PickerMode::File,
                    cx,
                    |panel| &panel.avatar_browse,
                    move |panel, result, cx| {
                        if !panel
                            .active_tab
                            .and_then(|i| panel.tabs.get(i))
                            .is_some_and(|tab| {
                                tab.node_id == id && tab.baseline.original().is_some()
                            })
                        {
                            return;
                        }
                        panel.avatars.update(cx, |store, cx| match result {
                            Ok(Some(path)) => store.change(id, Some(path), cx),
                            Ok(None) => (),
                            Err(()) => {
                                store.error =
                                    Some((id, "Cannot open the file chooser. Try again."));
                                cx.notify();
                            }
                        });
                    },
                );
            }));
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(div().flex_none().size(side).child(preview))
                    .child(choose)
                    .when(image.is_some(), |row| {
                        row.child(
                            Button::new("avatar-reset")
                                .small()
                                .ghost()
                                .label("Reset")
                                .accessibility_label("Reset avatar to schema icon")
                                .tooltip("Reset avatar to schema icon")
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.avatar_browse.invalidate();
                                    this.avatars
                                        .update(cx, |store, cx| store.change(id, None, cx));
                                })),
                        )
                    }),
            )
            .child(
                Label::new("Changes the local canvas immediately.")
                    .text_sm()
                    .w_full()
                    .whitespace_normal()
                    .text_color(theme.colors.text_muted),
            )
            .when_some(error, |row, (_, message)| {
                row.child(
                    Label::new(message)
                        .w_full()
                        .whitespace_normal()
                        .text_color(theme.colors.danger),
                )
            })
            .into_any_element()
    }

    fn set_visibility(
        &mut self,
        owner: u_forge_core::ObjectId,
        field: &str,
        choice: Option<Visibility>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self
            .active_tab
            .and_then(|i| self.tabs.get_mut(i))
            .filter(|tab| tab.node_id == owner && tab.active_subtab == SubTab::Properties)
        else {
            return;
        };
        let overrides = &mut tab.baseline.node.visibility_overrides;
        if let Some(choice) = choice {
            overrides.insert(field.to_owned(), choice);
        } else {
            overrides.remove(field);
        }
        tab.recompute_dirty();
        cx.notify();
    }

    fn open_tab_menu(
        &mut self,
        index: usize,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let node_id = tab.node_id;
        let state = ContextActionState {
            tab_dirty: tab.dirty,
            can_move_tab_left: index > 0,
            can_move_tab_right: index + 1 < self.tabs.len(),
        };
        let owner = cx.weak_entity();
        self.tab_context_menu = Some(Popup::open(
            position,
            self.focus.clone(),
            window,
            cx,
            |panel| &mut panel.tab_context_menu,
            |menu| {
                context_items(
                    menu.accessibility_label("Details tab"),
                    ContextScope::DetailsTab,
                    state,
                    tab.pinned,
                    move |action, cx| {
                        owner
                            .update(cx, |panel, cx| {
                                let Some(index) =
                                    panel.tabs.iter().position(|tab| tab.node_id == node_id)
                                else {
                                    return;
                                };
                                let tab = &mut panel.tabs[index];
                                match action {
                                    ContextActionId::ToggleTabPinned => {
                                        if !tab.dirty {
                                            tab.pinned = !tab.pinned
                                        }
                                    }
                                    ContextActionId::MoveTabLeft => {
                                        panel.move_tab(index, index.saturating_sub(1), cx)
                                    }
                                    ContextActionId::MoveTabRight => {
                                        panel.move_tab(index, index + 1, cx)
                                    }
                                    ContextActionId::CloseTab => {
                                        if tab.dirty {
                                            cx.emit(CloseDirtyTabRequested(index))
                                        } else {
                                            panel.close_tab(index, cx);
                                        }
                                    }
                                    _ => unreachable!("Details tab command"),
                                }
                                cx.notify();
                            })
                            .ok();
                    },
                )
            },
        ));
    }
}

// ── Edge section rendering (split out for readability) ───────────────────────

impl NodeEditorPanel {
    fn render_edges_section(
        &mut self,
        active_idx: usize,
        incident: std::collections::HashMap<u_forge_core::EdgeKey, u_forge_core::Edge>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = *UiTheme::get(cx);
        let tab = match self.tabs.get(active_idx) {
            Some(t) => t,
            None => return div().into_any_element(),
        };

        let edge_count = tab.edited_edges.len();
        let has_edges = edge_count > 0;

        let mut section = div()
            .id("edges-section")
            .track_scroll(&tab.browser.scroll)
            .pt_2()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .px_3()
            .pb_3()
            .gap(px(4.0));
        section.style().flex_grow = Some(1.0);
        section.style().flex_shrink = Some(1.0);
        section.style().flex_basis = Some(relative(0.).into());

        section = section.child(self.directed_rows(active_idx, incident, window, cx));
        // ── Edge rows ─────────────────────────────────────────────────────
        let snapshot = self.snapshot.read();
        if has_edges {
            self.object_fields.refresh(&snapshot);
        }
        for ei in 0..edge_count {
            let tab = &self.tabs[active_idx];
            let edge = &tab.edited_edges[ei];

            if let Some(inverse) = tab.inverse_field(edge, &snapshot, &self.object_fields, cx) {
                section = section.child(inverse);
                continue;
            }
            let to_btn = div().flex_1().min_w_0().child(self.object_fields.select(
                super::relationships::Target::Edge(ei),
                Some(ei),
                tab,
                &snapshot,
                window,
                cx,
            ));

            // Edge type text field
            let type_field = {
                let tab = &self.tabs[active_idx];
                if let Some(entity) = tab.edge_type_entities.get(ei) {
                    div()
                        .id(SharedString::from(format!("edge-type-{}", ei)))
                        .w(gpui::rems(9.))
                        .min_w_0()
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

            // Delete button
            let delete_btn = div().debug_selector(|| format!("remove-edge-{ei}")).child(
                Button::new(format!("edge-del-{ei}"))
                    .ghost()
                    .xsmall()
                    .icon(IconName::MinusCircle)
                    .tooltip("Remove this relationship")
                    .on_click(cx.listener(move |this, _, _, cx| this.remove_edge_row(ei, cx))),
            );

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
                .when_some(
                    edge.to.filter(|id| snapshot.id_to_idx.contains_key(id)),
                    |row, id| {
                        let open = format!("Open {} in Details", self.object_fields.title(id));
                        row.child(
                            Self::entity_link(id, "Open".into(), cx)
                                .accessibility_label(open.clone())
                                .tooltip(open),
                        )
                    },
                )
                .child(delete_btn);

            section = section.child(row);
        }

        // ── "+ Add Relationship" button ──────────────────────────────────
        let mut add_btn = Button::new("edge-add-btn")
            .label("Add Relationship")
            .icon(gpui::assets::IconName::Plus)
            .on_click(cx.listener(|this, _, _, cx| this.add_edge_row(cx)));
        // Shrink to content width instead of stretching to fill the column.
        add_btn.style().align_self = Some(gpui::AlignItems::Start);
        let tab = &self.tabs[active_idx];
        let ontology = tab.baseline.ontology();
        if ontology.is_empty()
            || ontology
                .edge_names()
                .any(|label| !super::directed::exact(&tab.baseline, label))
        {
            section = section.child(add_btn);
        }

        section
            .vertical_scrollbar(&tab.browser.scroll)
            .into_any_element()
    }
}
