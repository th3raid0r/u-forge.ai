//! The pin belongs to this canvas, not to SelectionModel or Details.
#[cfg(test)]
mod tests;
use super::*;
use gpui::component::{
    Sizable,
    button::{Button, ButtonVariants},
    scroll::ScrollableElement,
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
        }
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

    pub(super) fn viewpoint_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.selection.read(cx).selected_node_id;
        let snap = self.snapshot.read();
        let lookup = |id| snap.id_to_idx.get(&id).map(|&i| &snap.nodes[i]);
        let pinned = self.lens.pin.and_then(lookup);
        let shortcut = selected.and_then(lookup).filter(|n| actor(n));
        let mut panel = div()
            .absolute()
            .top_1()
            .left_1()
            .max_w(gpui::relative(0.96))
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
            .occlude()
            .rounded_md()
            .bg(rgba(0x11111bf5))
            .text_color(rgb(0xcdd6f4))
            .text_xs()
            .p_1()
            .gap_1();
        let mut bar = div().flex().flex_none().flex_wrap().items_center().gap_1();
        if let Some(node) = pinned {
            panel = panel.child(div().flex_none().truncate().child(format!(
                "Viewpoint · {} · {:.8}",
                node.name,
                node.id.to_string()
            )));
            bar = bar
                .child(
                    Button::new("viewpoint-change")
                        .xsmall()
                        .label("Change")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.lens.choosing = !this.lens.choosing;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("viewpoint-why")
                        .xsmall()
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
                .child(
                    Button::new("viewpoint-off")
                        .xsmall()
                        .label("Off")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.lens = Lens::default();
                            cx.notify();
                        })),
                );
        } else {
            bar = bar.child(
                Button::new("viewpoint-toggle")
                    .xsmall()
                    .label("Viewpoint")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.lens.choosing = !this.lens.choosing;
                        cx.notify();
                    })),
            );
        }
        panel = panel.child(bar);
        if !snap.item_links.is_empty() && !self.lens.choosing && !self.lens.inspecting {
            panel = panel.child("◇ Item link");
        }
        if self.lens.choosing {
            let mut actors = snap.nodes.iter().filter(|n| actor(n)).collect::<Vec<_>>();
            actors.sort_by_cached_key(|n| (n.name.to_lowercase(), n.id.to_string()));
            if let Some(node) = shortcut {
                let id = node.id;
                panel = panel.child(
                    Button::new("viewpoint-selected")
                        .xsmall()
                        .label("Use selected actor")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.pin_actor(id, cx);
                        })),
                );
            }
            if actors.is_empty() {
                return panel.child("No actors in this world.");
            }
            let mut choices = div().id("viewpoint-actors").min_h_0().overflow_y_scroll();
            for node in actors {
                let id = node.id;
                choices = choices.child(
                    div()
                        .mb_1()
                        .child(
                            Button::new(SharedString::from(format!("viewpoint-{id}")))
                                .ghost()
                                .xsmall()
                                .label(node.name.clone())
                                .tooltip(format!("Pin {} · {id}", node.name))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.pin_actor(id, cx);
                                })),
                        )
                        .child(div().child(id.to_string())),
                );
            }
            return panel.child(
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
                panel = panel.child(
                    div()
                        .flex_none()
                        .child("+ Connected  · Public  – Unavailable"),
                );
                let subject = selected.unwrap_or(view.id);
                let mut list = div()
                    .id(SharedString::from(format!("why-{}-{subject}", view.id)))
                    .min_h_0()
                    .overflow_y_scroll();
                for (cue, content) in explain(view, subject) {
                    let (marker, color) = match cue.availability {
                        Availability::Connected => ("+", 0xf9e2af),
                        Availability::Background => ("·", 0xcdd6f4),
                        Availability::Unavailable => ("–", 0xa6a6b0),
                    };
                    list = list.child(
                        div()
                            .mt_1()
                            .text_color(rgb(color))
                            .child(div().child(format!("{marker} {}", reason(cue.basis))))
                            .child(div().pl_2().child(content)),
                    );
                }
                panel = panel.w(px(330.)).max_w(gpui::relative(0.47)).child(
                    list.pr_2()
                        .track_scroll(&self.lens.reasons)
                        .vertical_scrollbar(&self.lens.reasons),
                );
            } else {
                panel = panel
                    .child("Cap / bold: connected")
                    .child("Plain: public context")
                    .child("Grey / crossed: unavailable");
            }
        } else if pinned.is_some() {
            panel = panel.child("Reading viewpoint…");
        }
        panel
    }
}

fn reason(basis: Basis) -> &'static str {
    match basis {
        Basis::Viewpoint => "Pinned actor",
        Basis::OwnPrivate => "Own private information",
        Basis::Public => "Public · not necessarily known",
        Basis::Direct => "Direct connection",
        Basis::Disclosure => "Attributed disclosure",
        Basis::Unmarked => "No visibility declared",
        Basis::Private => "Private to another",
        Basis::HiddenEndpoint => "Unavailable endpoint or item",
    }
}

fn explain(view: &Viewpoint, subject: ObjectId) -> Vec<(Cue, String)> {
    let Some(node) = view.nodes.get(&subject) else {
        return Vec::new();
    };
    let mut rows = vec![(node.cue.identity, node.object.name.clone())];
    for key in &node.incident {
        let link = &view.links[key];
        let endpoint =
            |id: ObjectId| format!("{} ({:.8})", view.nodes[&id].object.name, id.to_string());
        if let (Some(cue), Some(speech)) = (link.cue.speech, &link.speech) {
            rows.push((
                cue,
                format!(
                    "{} told {}: “{}” {}",
                    view.nodes[&key.from].object.name,
                    view.nodes[&key.to].object.name,
                    speech.message,
                    speech.when.as_deref().unwrap_or("")
                ),
            ));
        }
        let mut text = link
            .edge
            .display_line(&endpoint(key.from), &endpoint(key.to));
        for (k, v) in &link.edge.metadata {
            if !link.speech_fields.contains(k) {
                text.push_str(&format!(" · {k}: {v}"));
            }
        }
        rows.push((link.cue.row, text));
    }
    for (key, &cue) in &node.cue.properties {
        let value = &node.object.properties[key];
        if let Some(items) = value.as_array().filter(|items| !items.is_empty()) {
            rows.extend(
                items
                    .iter()
                    .map(|item| (cue, format!("{key}: {}", readable(item)))),
            );
        } else {
            rows.push((cue, format!("{key}: {}", readable(value))));
        }
    }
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
