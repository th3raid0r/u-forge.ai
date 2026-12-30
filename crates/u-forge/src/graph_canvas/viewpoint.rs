//! The pin belongs to this canvas, not to SelectionModel or Details.
#[cfg(test)]
mod tests;
use super::*;
use crate::UiTheme;
use gpui::component::{
    Selectable, Sizable,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    scroll::{ScrollableElement, Scrollbar, ScrollbarMode},
    tooltip::Tooltip,
};
use u_forge_core::graph::viewpoint::{Basis, Cue};
use u_forge_graph_view::viewpoint::Viewpoint;

#[derive(Default)]
pub(super) struct Lens {
    pin: Option<ObjectId>,
    pub(super) view: Option<Arc<Viewpoint>>,
    task: Option<gpui::Task<()>>,
    choosing: bool,
    inspecting: bool,
    failed: bool,
    choices: gpui::ScrollHandle,
    pub(super) reasons: gpui::ScrollHandle,
}

#[cfg(feature = "ui-driver")]
impl crate::GraphOnlyDriver {
    pub fn canvas_focused(view: &crate::AppView, window: &Window, cx: &gpui::App) -> bool {
        view.graph_canvas.read(cx).focus.is_focused(window)
    }

    /// Read the published lens, not just the pending request.
    pub fn viewpoint_state(
        view: &crate::AppView,
        cx: &gpui::App,
    ) -> (Option<ObjectId>, Option<ObjectId>) {
        let canvas = view.graph_canvas.read(cx);
        (
            canvas.selection.read(cx).selected_node_id,
            canvas.lens.view.as_ref().map(|lens| lens.id),
        )
    }
}

pub(super) fn actor(node: &u_forge_graph_view::NodeView) -> bool {
    node.object_type.eq_ignore_ascii_case("actor")
        || node.object_type.eq_ignore_ascii_case("character")
}

impl GraphCanvas {
    pub(crate) fn refresh_viewpoint(
        &mut self,
        graph: &Arc<KnowledgeGraph>,
        cx: &mut Context<Self>,
    ) {
        if !Arc::ptr_eq(&self.graph, graph) {
            self.graph = graph.clone();
            self.lens = Lens::default();
            self.filters = Default::default();
            self.layout = layout::CUSTOM;
            self.force = None;
            self.layout_menu = None;
            self.view = None;
            self.dragging_node = None;
            self.first_click = None;
            self.panning = false;
        }
        self.refresh_filters();
        if let Some(id) = self.lens.pin {
            if !self.snapshot.read().id_to_idx.contains_key(&id) {
                self.lens = Lens::default();
            } else {
                self.pin(id, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn pin_actor(&mut self, id: ObjectId, cx: &mut Context<Self>) {
        let eligible = {
            let snap = self.snapshot.read();
            snap.id_to_idx
                .get(&id)
                .is_some_and(|&i| actor(&snap.nodes[i]))
        };
        if eligible {
            self.lens.choosing = false;
            self.pin(id, cx);
        }
    }

    fn pin(&mut self, id: ObjectId, cx: &mut Context<Self>) {
        let graph = self.graph.clone();
        self.lens.reasons = Default::default();
        self.lens.pin = Some(id);
        self.lens.failed = false;
        self.lens.view = None;
        // Replacing the owned foreground task cancels publication, including
        // on A -> B -> A. A background read has no side effects.
        self.lens.task = Some(cx.spawn(async move |this, cx| {
            loop {
                let revision = graph.canvas_revision();
                let reader = graph.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move { Viewpoint::read(&reader, id) })
                    .await;
                if graph.canvas_revision() != revision {
                    continue;
                }
                let _ = this.update(cx, |canvas, cx| {
                    if canvas.lens.pin != Some(id) || !Arc::ptr_eq(&graph, &canvas.graph) {
                        return;
                    }
                    match result {
                        Ok(view) => canvas.lens.view = Some(Arc::new(view)),
                        Err(error) => {
                            tracing::warn!(%error, "Cannot prepare viewpoint");
                            canvas.lens.failed = true;
                        }
                    }
                    cx.notify();
                });
                break;
            }
        }));
        cx.notify();
    }

    pub(super) fn viewpoint_controls(
        &self,
        panel_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let panel = self.viewpoint_panel(cx);
        // A pin still affects the drawing. Keep it identifiable and reversible.
        let compact_pin = self.lens.pin.and_then(|id| {
            let snap = self.snapshot.read();
            let node = &snap.nodes[*snap.id_to_idx.get(&id)?];
            let theme = UiTheme::get(cx);
            let detail = format!(
                "{} · {id}\nEnlarge the graph for Viewpoint controls.",
                node.name
            );
            Some(
                div()
                    .id("compact-viewpoint")
                    .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
                    .p_1()
                    .child(div().text_color(theme.colors.text_muted).child("Viewpoint"))
                    .when_some(self.lens.view.as_deref(), |panel, view| {
                        panel.child(div().text_color(theme.colors.accent).child(summary(view)))
                    })
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .items_center()
                            .child(div().min_w_0().truncate().child(node.name.clone()))
                            .child(off_button(self.focus.clone(), cx)),
                    ),
            )
        });
        let compact = overlay(UiTheme::get(cx))
            .p_1()
            .children(compact_pin)
            .child(self.sizing_control(cx))
            .child(self.edge_labels_control(cx));
        gpui::container_query(move |size, window, _| {
            let overlay = if panels_fit(size, window) {
                panel.id("viewpoint-panel")
            } else {
                // Leave the Layout and Filters row clear even with a disabled count.
                compact.id("compact-graph-controls").top(gpui::rems(2.75))
            };
            div()
                .relative()
                .size_full()
                .on_children_prepainted(move |bounds, _, _| {
                    panel_bounds.set(bounds.first().copied());
                })
                .child(overlay.debug_selector(|| "graph-viewpoint-panel".into()))
        })
        .absolute()
        .top_0()
        .left_0()
    }

    fn edge_labels_control(&self, cx: &mut Context<Self>) -> Checkbox {
        Checkbox::new("graph-edge-labels")
            .small()
            .label("Edge labels")
            .accessibility_label("Edge labels")
            .checked(self.show_edge_labels)
            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                this.show_edge_labels = *checked;
                cx.notify();
            }))
    }

    fn sizing_control(&self, cx: &mut Context<Self>) -> Checkbox {
        Checkbox::new("graph-size-connections")
            .small()
            .label("Size by links")
            .accessibility_label("Size icons by connection count")
            .tooltip("Size icons by connection count")
            .checked(self.by_connections)
            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                this.by_connections = *checked;
                cx.notify();
            }))
    }

    fn viewpoint_panel(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = *UiTheme::get(cx);
        let selected = self.selection.read(cx).selected_node_id;
        let snap = self.snapshot.read();
        let lookup = |id| snap.id_to_idx.get(&id).map(|&i| &snap.nodes[i]);
        let pinned = self.lens.pin.and_then(lookup);
        let shortcut = selected.and_then(lookup).filter(|n| actor(n));
        let mut panel = overlay(&theme)
            .max_h(gpui::relative(0.94))
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                let handle = if this.lens.choosing {
                    &this.lens.choices
                } else if this.lens.inspecting {
                    &this.lens.reasons
                } else {
                    return;
                };
                let height = handle.bounds().size.height;
                let delta = match event.keystroke.key.as_str() {
                    "pageup" => height,
                    "pagedown" => -height,
                    _ => return,
                };
                let y = (handle.offset().y + delta).clamp(-handle.max_offset().y, px(0.));
                handle.set_offset(point(px(0.), y));
                cx.stop_propagation();
                cx.notify();
            }))
            .p_2()
            .gap_1();
        let picker = if let Some(node) = pinned {
            panel = panel.max_w(gpui::relative(0.47)).child(
                div()
                    .flex_none()
                    .text_color(theme.colors.text_muted)
                    .child("Viewpoint"),
            );
            Button::new("viewpoint-change")
                .link()
                .role(gpui::accesskit::Role::Button)
                .dropdown_caret(true)
                .max_w_full()
                .h_6()
                .label(node.name.clone())
                .accessibility_label(format!("Choose viewpoint: {} · {}", node.name, node.id))
                .tooltip(format!("Choose viewpoint\n{} · {}", node.name, node.id))
        } else {
            Button::new("viewpoint-toggle").label("Viewpoint")
        }
        .small()
        .selected(self.lens.choosing)
        .toggled(self.lens.choosing)
        .track_focus(&self.viewpoint_trigger)
        .on_click(cx.listener(|this, _, window, cx| {
            this.lens.choosing = !this.lens.choosing;
            this.viewpoint_trigger.focus(window, cx);
            cx.notify();
        }));
        let mut bar = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(picker);
        if pinned.is_some() {
            bar = bar
                .child(
                    Button::new("viewpoint-why")
                        .small()
                        .label(if self.lens.inspecting && !self.lens.choosing {
                            "Hide"
                        } else {
                            "Why?"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.lens.inspecting = this.lens.choosing || !this.lens.inspecting;
                            this.lens.choosing = false;
                            cx.notify();
                        })),
                )
                .child(off_button(self.viewpoint_trigger.clone(), cx));
        }
        panel = panel
            .child(bar)
            .child(self.sizing_control(cx))
            .child(self.edge_labels_control(cx));
        if self.lens.choosing {
            let mut actors = snap.nodes.iter().filter(|n| actor(n)).collect::<Vec<_>>();
            actors.sort_by_cached_key(|n| (n.name.to_lowercase(), n.id.to_string()));
            if actors.is_empty() {
                return panel.child("No actors in this universe.");
            }
            panel = panel.child(
                div()
                    .flex_none()
                    .text_color(theme.colors.text_muted)
                    .child("Double-click an actor on the graph to pin."),
            );
            if let Some(node) = shortcut {
                let id = node.id;
                panel = panel.child(
                    Button::new("viewpoint-selected")
                        .small()
                        .label("Use selected actor")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.pin_actor(id, cx);
                            this.viewpoint_trigger.focus(window, cx);
                        })),
                );
            }
            let mut choices = div().id("viewpoint-actors").min_h_0().overflow_y_scroll();
            for group in actors.chunk_by(|a, b| a.name.eq_ignore_ascii_case(&b.name)) {
                let duplicate = group.len() > 1;
                for node in group {
                    let id = node.id;
                    choices = choices.child(
                        Button::new(SharedString::from(format!("viewpoint-{id}")))
                            .ghost()
                            .small()
                            .h_auto()
                            .w_full()
                            .py_1()
                            .selected(self.lens.pin == Some(id))
                            .accessibility_label(if duplicate {
                                format!("{} · {id}", node.name)
                            } else {
                                node.name.clone()
                            })
                            .tooltip(format!("Pin {} · {id}", node.name))
                            .child(
                                div()
                                    .w_full()
                                    .whitespace_normal()
                                    .child(div().child(node.name.clone()))
                                    .when(duplicate, |row| {
                                        row.child(
                                            div()
                                                .text_size(theme.typography.caption)
                                                .text_color(theme.colors.text_muted)
                                                .child(id.to_string()),
                                        )
                                    }),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.pin_actor(id, cx);
                                this.viewpoint_trigger.focus(window, cx);
                            })),
                    );
                }
            }
            return panel.w(px(320.)).max_w(gpui::relative(0.96)).child(
                choices
                    .track_scroll(&self.lens.choices)
                    .vertical_scrollbar(&self.lens.choices),
            );
        }
        if self.lens.failed {
            return panel
                .w(px(250.))
                .child("Cannot apply viewpoint. Check name visibility and relationship rules.");
        }
        if let Some(view) = &self.lens.view {
            if self.lens.inspecting {
                let subject = selected.unwrap_or(view.id);
                if subject != view.id
                    && let Some(node) = view.nodes.get(&subject)
                {
                    let detail = format!("{} · {subject}", node.object.name);
                    panel = panel.child(
                        div()
                            .id("viewpoint-subject")
                            .flex_none()
                            .truncate()
                            .text_color(theme.colors.text_muted)
                            .child(format!("About: {}", node.object.name))
                            .tooltip(move |window, cx| {
                                Tooltip::new(detail.clone()).build(window, cx)
                            }),
                    );
                }
                let mut list = div()
                    .id(SharedString::from(format!("why-{}-{subject}", view.id)))
                    .min_h_0()
                    .overflow_y_scroll();
                if let Some(evidence) = likelihood(view, subject) {
                    list = list.child(
                        div()
                            .mb_2()
                            .when(view.likely.contains(&subject), |row| {
                                row.text_color(theme.colors.accent)
                            })
                            .child(evidence),
                    );
                }
                for (index, (cue, content, identities)) in
                    explain(view, subject).into_iter().enumerate()
                {
                    let color = match cue.availability {
                        Availability::Connected => theme.colors.warning,
                        Availability::Background => theme.colors.text,
                        Availability::Unavailable => theme.colors.text_muted,
                    };
                    list = list.child(
                        div()
                            .mb_2()
                            .text_color(color)
                            .child(
                                div()
                                    .text_size(theme.typography.chrome)
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(reason(cue.basis)),
                            )
                            .child(div().child(content))
                            .id(("viewpoint-evidence", index))
                            .when_some(identities, |row, ids| {
                                row.tooltip(move |window, cx| {
                                    Tooltip::new(ids.clone()).build(window, cx)
                                })
                            }),
                    );
                }
                panel = panel.w(px(330.)).child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .min_h_0()
                        .child(list.pr_3().track_scroll(&self.lens.reasons))
                        .child(
                            Scrollbar::vertical(&self.lens.reasons)
                                .id("viewpoint-scroll")
                                .mode(ScrollbarMode::Always),
                        ),
                );
            } else {
                panel = panel
                    .child(legend_row(Availability::Connected, false, "Direct or told"))
                    .child(likely_legend(view, &theme))
                    .child(legend_row(
                        Availability::Background,
                        false,
                        "Public context",
                    ))
                    .child(legend_row(Availability::Unavailable, false, "Unavailable"));
            }
        } else if pinned.is_some() {
            panel = panel.child("Reading viewpoint…");
        }
        drop(snap);
        if !self.displayed().read().item_links.is_empty() && !self.lens.inspecting {
            panel = panel.child(legend_row(
                Availability::Background,
                true,
                "Link to a list item",
            ));
        }
        panel
    }
}

fn overlay(theme: &UiTheme) -> gpui::Div {
    div()
        .absolute()
        .top_1()
        .left_1()
        .max_w(gpui::relative(0.96))
        .occlude()
        .rounded_md()
        .bg(theme.colors.input_surface)
        .text_color(theme.colors.text)
        .text_size(theme.typography.label)
}

fn off_button(return_focus: FocusHandle, cx: &mut Context<GraphCanvas>) -> Button {
    Button::new("viewpoint-off")
        .small()
        .label("Off")
        .on_click(cx.listener(move |this, _, window, cx| {
            this.lens = Lens::default();
            return_focus.focus(window, cx);
            cx.notify();
        }))
}

fn legend_row(emphasis: Availability, item: bool, label: &'static str) -> gpui::Div {
    let sample = canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let colors = UiTheme::get(cx).colors;
            let center = point(bounds.left(), bounds.center().y);
            let line = arrows::Arrow {
                edge_type: String::new(),
                from: Vec2::new(if item { ANCHOR_RADIUS } else { 0. }, 0.),
                controls: None,
                to: Vec2::new(if item { 36. } else { 24. }, 0.),
                emphasis,
                item,
            };
            let sample = [line];
            paint_edges(window, center, &sample, &colors);
            paint_anchors(window, center, &sample, &colors);
            if !item {
                let node = Bounds::new(center + point(px(26.), px(-5.)), size(px(12.), px(12.)));
                let (color, radius) = match emphasis {
                    Availability::Unavailable => (0x9395a4, 0.),
                    _ => (0xcdd6f4, 4.),
                };
                window.paint_quad(fill(node, rgb(color)).corner_radii(px(radius)));
                if emphasis == Availability::Connected {
                    window.paint_quad(fill(
                        Bounds::new(node.origin - point(px(0.), px(5.)), size(px(12.), px(3.))),
                        rgb(0xf9e2af),
                    ));
                }
            }
        },
    )
    .flex_none()
    .w(px(38.))
    .h(px(20.));
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(sample)
        .child(div().min_w_0().child(label))
}

fn summary(view: &Viewpoint) -> String {
    format!(
        "Likely · {} of {} public",
        view.likely.len(),
        view.background_count
    )
}

fn likely_legend(view: &Viewpoint, theme: &UiTheme) -> impl IntoElement + use<> {
    let ranked = view
        .likely
        .iter()
        .enumerate()
        .map(|(i, id)| format!("{}. {}", i + 1, view.nodes[id].object.name))
        .collect::<Vec<_>>()
        .join("\n");
    div()
        .id("viewpoint-likely")
        .flex()
        .items_center()
        .gap_2()
        .text_color(theme.colors.accent)
        .child(
            div()
                .flex_none()
                .w(px(38.))
                .flex()
                .justify_end()
                .pr(px(2.))
                .child(div().w(px(8.)).h(px(3.)).bg(theme.colors.accent)),
        )
        .child(div().min_w_0().child(summary(view)))
        .tooltip(move |window, cx| {
            Tooltip::new(format!(
                "Public highlights, not firsthand knowledge.\nSelect any subject and open Why?\n{ranked}"
            ))
            .build(window, cx)
        })
}

fn likelihood(view: &Viewpoint, subject: ObjectId) -> Option<String> {
    let node = view.nodes.get(&subject)?;
    if node.cue.identity.availability != Availability::Background {
        return None;
    }
    let status = match view.likely.iter().position(|&id| id == subject) {
        Some(i) => format!("Likely #{} of {}", i + 1, view.likely.len()),
        None => "Public · outside the shortlist".to_owned(),
    };
    let evidence = &node.familiarity;
    let mut detail = match evidence.public_links {
        1 => "1 public link".to_owned(),
        n => format!("{n} public links"),
    };
    if let Some(via) = evidence.via {
        detail.push_str(&format!(
            " · two links away via {}",
            view.nodes[&via].object.name
        ));
    }
    Some(format!("{status}\n{detail}"))
}

fn reason(basis: Basis) -> &'static str {
    match basis {
        Basis::Viewpoint => "Pinned actor",
        Basis::OwnPrivate => "Own private information",
        Basis::Public => "Public · not necessarily known",
        Basis::Direct => "Direct connection",
        Basis::Disclosure => "Message received",
        Basis::Unmarked => "No visibility declared",
        Basis::Private => "Private to someone else",
        Basis::HiddenEndpoint => "Unavailable endpoint or item",
    }
}

fn explain(view: &Viewpoint, subject: ObjectId) -> Vec<(Cue, String, Option<String>)> {
    let Some(node) = view.nodes.get(&subject) else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    // The message already names its sender and explains the connection.
    if node.cue.identity.basis != Basis::Disclosure {
        rows.push((node.cue.identity, node.object.name.clone(), None));
    }
    for key in &node.incident {
        let link = &view.links[key];
        let from = &view.nodes[&key.from].object;
        let to = &view.nodes[&key.to].object;
        let identities = format!("{} · {}\n{} · {}", from.name, from.id, to.name, to.id);
        if let (Some(cue), Some(speech)) = (link.cue.speech, &link.speech) {
            rows.push((
                cue,
                format!(
                    "{} told {}: “{}” {}",
                    from.name,
                    to.name,
                    speech.message,
                    speech.when.as_deref().unwrap_or("")
                ),
                Some(identities.clone()),
            ));
        }
        let mut text = link.edge.display_line(&from.name, &to.name);
        for (k, v) in &link.edge.metadata {
            if !link.speech_fields.contains(k) {
                text.push_str(&format!(" · {k}: {v}"));
            }
        }
        rows.push((link.cue.row, text, Some(identities)));
    }
    for (key, &cue) in &node.cue.properties {
        let value = &node.object.properties[key];
        if let Some(items) = value.as_array().filter(|items| !items.is_empty()) {
            rows.extend(
                items
                    .iter()
                    .map(|item| (cue, format!("{key}: {}", readable(item)), None)),
            );
        } else {
            rows.push((cue, format!("{key}: {}", readable(value)), None));
        }
    }
    // Don't bury personal evidence below a hub's many public routes.
    rows.sort_by_key(|(cue, ..)| cue.availability != Availability::Connected);
    rows
}

fn readable(value: &serde_json::Value) -> String {
    use serde_json::Value;
    match value {
        Value::String(s) => s.clone(),
        Value::Object(fields) if !fields.is_empty() => fields
            .iter()
            .map(|(name, v)| format!("{name}: {}", readable(v)))
            .collect::<Vec<_>>()
            .join(" · "),
        Value::Array(items) if !items.is_empty() => {
            items.iter().map(readable).collect::<Vec<_>>().join("; ")
        }
        _ => value.to_string(),
    }
}
