//! Filter choices belong to the canvas, not to the world or the current camera.
#[cfg(test)]
mod tests;
use super::*;
use gpui::base::TestSupportExt as _;
use gpui::component::{
    Icon, Selectable, Sizable,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    scroll::ScrollableElement,
    tooltip::Tooltip,
};
use std::collections::HashSet;

pub(super) fn connection_badge(
    node: &scene::NodeCmd,
    name: &str,
    cx: &gpui::App,
) -> gpui::AnyElement {
    let count = node.hidden_connections;
    let noun = if count == 1 {
        "connection"
    } else {
        "connections"
    };
    let explanation = format!("{name}: {count} {noun} hidden by node filters");
    let theme = crate::UiTheme::get(cx);
    div()
        .id(SharedString::from(format!("graph-hidden-{}", node.id)))
        .role(gpui::Role::Image)
        .aria_label(explanation.clone())
        .tooltip(move |window, cx| Tooltip::new(explanation.clone()).build(window, cx))
        .flex()
        .items_center()
        .gap_1()
        .px_1()
        .rounded_md()
        .bg(theme.colors.elevated_surface)
        .text_color(theme.colors.text)
        .text_size(theme.typography.label)
        .child(Icon::new(gpui::assets::IconName::EyeOff).small())
        .child(count.to_string())
        .test_support()
        .into_any_element()
}

#[derive(Default)]
pub(super) struct Filters {
    pub(super) open: bool,
    groups: crate::node_panel::GroupVisibility,
    nodes: HashSet<String>,
    edges: HashSet<String>,
    scroll: gpui::ScrollHandle,
}

impl Filters {
    fn visible(&self, node: &u_forge_graph_view::NodeView) -> bool {
        !self.nodes.contains(&node.object_type) && self.groups.visible(node.id)
    }
}

#[derive(Clone, Copy)]
enum Group {
    Nodes,
    Links,
}

impl Group {
    fn options(self, snap: &GraphSnapshot) -> &[String] {
        match self {
            Self::Nodes => &snap.legend_types,
            Self::Links => &snap.edge_types,
        }
    }

    fn hidden(self, filters: &mut Filters) -> &mut HashSet<String> {
        match self {
            Self::Nodes => &mut filters.nodes,
            Self::Links => &mut filters.edges,
        }
    }
}

impl GraphCanvas {
    pub(crate) fn set_groups(
        &mut self,
        groups: crate::node_panel::GroupVisibility,
        cx: &mut Context<Self>,
    ) {
        self.filters.groups = groups;
        self.refresh_filters();
        cx.notify();
    }

    /// The full snapshot is shared with World, Details and search. Use this
    /// view for canvas geometry, including gestures and fitting.
    pub(super) fn displayed(&self) -> &Arc<RwLock<GraphSnapshot>> {
        self.view.as_ref().unwrap_or(&self.snapshot)
    }

    /// Called before publishing a structural change. A filtered drag belongs
    /// only to the compact view until release; the new type may be hidden.
    pub(crate) fn reconcile_snapshot_refresh(&mut self, refreshed: &mut GraphSnapshot) {
        let current = self.snapshot.read();
        if self.view.is_some() {
            refreshed.retain_custom_positions(&current);
        } else {
            self.dragging_node = reconcile_dragged_node(self.dragging_node, &current, refreshed);
        }
    }

    pub(super) fn refresh_filters(&mut self) {
        let mut source = self.snapshot.write();
        source.place_pending_nodes(|n| self.filters.visible(n), &self.filters.edges);
        self.filters
            .nodes
            .retain(|t| source.type_counts.contains_key(t));
        self.filters.edges.retain(|t| source.edge_types.contains(t));
        if self.layout.is_custom()
            && self.filters.nodes.is_empty()
            && self.filters.edges.is_empty()
            && self.filters.groups.all_visible()
        {
            if let Some(previous) = self.view.take() {
                self.dragging_node =
                    reconcile_dragged_node(self.dragging_node, &previous.read(), &mut source);
            }
            return;
        }
        let mut view = source.filtered(|n| self.filters.visible(n), &self.filters.edges);
        if let Some(force) = &mut self.force {
            force.pins.retain(|id, _| source.id_to_idx.contains_key(id));
        }
        drop(source);
        if let Some(arrange) = self.layout.arrange {
            arrange(&mut view);
        }
        if self.layout.is_force() {
            // Grid seeds only new arrivals. Keep the current geometry intact
            // so the changed springs take effect as motion, not a jump.
            if let (Some(force), Some(previous)) = (&self.force, &self.view) {
                let previous = previous.read();
                for i in 0..view.nodes.len() {
                    let id = view.nodes[i].id;
                    if let Some(&p) = force.pins.get(&id).or_else(|| {
                        previous
                            .id_to_idx
                            .get(&id)
                            .map(|&j| &previous.nodes[j].position)
                    }) {
                        view.move_node(i, p);
                    }
                }
            }
            self.force.get_or_insert_default().motion.wake();
        }
        self.dragging_node = if self.layout.draggable {
            reconcile_dragged_node(self.dragging_node, &self.displayed().read(), &mut view)
        } else {
            // A press on a fixed node must not copy its old position over a new layout.
            self.dragging_node
                .filter(|id| view.id_to_idx.contains_key(id))
        };
        // Edge filters alone can change the rings. Keep the user's camera
        // across refreshes that leave the displayed geometry unchanged.
        let refit = !self.layout.draggable && {
            let previous = self.displayed().read();
            previous.nodes.len() != view.nodes.len()
                || view.nodes.iter().any(|node| {
                    previous
                        .id_to_idx
                        .get(&node.id)
                        .is_none_or(|&i| previous.nodes[i].position != node.position)
                })
        };
        self.view = Some(Arc::new(RwLock::new(view)));
        if refit {
            self.fit_camera();
        }
    }

    pub(super) fn filter_controls(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = crate::UiTheme::get(cx);
        let hidden = self.filters.nodes.len() + self.filters.edges.len();
        let toggle = Button::new("graph-filters")
            .small()
            .label(if hidden == 0 {
                "Filters".to_owned()
            } else {
                format!("Filters ({hidden} off)")
            })
            .accessibility_label("Graph type filters")
            .tooltip("Show or hide node and link types")
            .toggled(self.filters.open)
            .selected(self.filters.open || hidden > 0)
            .on_click(cx.listener(|this, _, _, cx| {
                this.filters.open = !this.filters.open;
                cx.notify();
            }));
        let panel = div()
            .debug_selector(|| "graph-filter-panel".into())
            .absolute()
            .top_1()
            .right_1()
            .occlude()
            .max_h(gpui::relative(0.94))
            .max_w(gpui::relative(0.96))
            .flex()
            .flex_col()
            .gap_1()
            .p_1()
            .rounded_md()
            .bg(theme.colors.input_surface)
            .text_color(theme.colors.text)
            .text_size(theme.typography.label)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .flex_wrap()
                    .gap_1()
                    .justify_end()
                    .child(self.layout_control(cx))
                    .child(toggle),
            );
        let panel = panel.when(self.layout.is_force(), |panel| {
            panel.child("Drag to pin · Right-click to release")
        });
        if !self.filters.open {
            return panel;
        }
        let snap = self.snapshot.read();
        let mut list = div()
            .id("graph-type-list")
            .min_h_0()
            .px_1()
            .pr_3()
            .overflow_y_scroll();
        if snap.nodes.is_empty() {
            list = list.child("No nodes in this universe.");
        }
        for (group, title, hidden) in [
            (Group::Nodes, "Nodes", &self.filters.nodes),
            (Group::Links, "Links", &self.filters.edges),
        ] {
            let types = group.options(&snap);
            if types.is_empty() {
                continue;
            }
            let mut heading = div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap_1()
                .py_1()
                .child(
                    div()
                        .flex_1()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(title),
                );
            for (label, enabled) in [("All", true), ("None", false)] {
                heading = heading.child(
                    Button::new(SharedString::from(format!("graph-group-{title}-{label}")))
                        .small()
                        .ghost()
                        .label(label)
                        .accessibility_label(format!("{title}: {label}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let hidden = group.hidden(&mut this.filters);
                            hidden.clear();
                            if !enabled {
                                hidden.extend(group.options(&this.snapshot.read()).iter().cloned());
                            }
                            this.refresh_filters();
                            cx.notify();
                        })),
                );
            }
            list = list.child(heading);
            for kind in types {
                let name = kind.clone();
                let check = Checkbox::new(SharedString::from(format!("graph-{title}-{kind}")))
                    .small()
                    .label(kind.clone())
                    .tooltip(kind.clone())
                    .accessibility_label(format!("{title}: {kind}"))
                    .checked(!hidden.contains(kind))
                    .on_change(cx.listener(move |this, checked: &bool, _, cx| {
                        let hidden = group.hidden(&mut this.filters);
                        if *checked {
                            hidden.remove(&name);
                        } else {
                            hidden.insert(name.clone());
                        }
                        this.refresh_filters();
                        cx.notify();
                    }));
                let mut row = div().flex().gap_1().items_center().py_0p5();
                if matches!(group, Group::Nodes) {
                    let marker = snap.type_marker(kind);
                    let icon = snap.legend_icons.get(kind).cloned();
                    row = row.child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                paint_world_icon(window, bounds, marker, icon.as_deref());
                            },
                        )
                        .size_4()
                        .flex_none(),
                    );
                }
                list = list.child(row.child(check));
            }
        }
        // Leave room for the disabled count beside Layout so toggling the
        // first type doesn't wrap the header and move the rows under the pointer.
        panel.w(gpui::rems(17.)).child(
            list.track_scroll(&self.filters.scroll)
                .vertical_scrollbar(&self.filters.scroll),
        )
    }
}
