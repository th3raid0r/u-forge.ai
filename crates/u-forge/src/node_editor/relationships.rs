//! ID fields are views of the existing edge draft, not editable property copies.
use super::{NodeEditorPanel, field_spec::SubTab};
use gpui::{AnyElement, Context, MouseButton, MouseDownEvent, SharedString, div, prelude::*, rgb};
use u_forge_core::ObjectId;

impl super::EditorTab {
    /// Inverse rows describe the same edge and are edited at the source.
    pub(super) fn inverse_field(
        &self,
        edge: &super::EditableEdge,
        snap: &u_forge_graph_view::GraphSnapshot,
    ) -> Option<AnyElement> {
        if edge.to != Some(self.node_id) || edge.from == Some(self.node_id) {
            return None;
        }
        let selected = self.baseline.ontology().edge(&edge.edge_type)?;
        let source = &snap.nodes[*snap.id_to_idx.get(&edge.from?)?];
        let pair = selected
            .pairs
            .iter()
            .find(|p| p.source == source.object_type && p.target == self.object_type)?;
        Some(
            div()
                .px_3()
                .text_base()
                .debug_selector(|| format!("inverse-{}", pair.inverse))
                .child(format!("{}: {} [{}]", pair.inverse, source.name, source.id))
                .into_any_element(),
        )
    }
}

impl NodeEditorPanel {
    /// Mouse, keyboard and filter use the same ordered IDs, including homonyms.
    pub(super) fn edge_candidates(&self, filter: &str) -> Vec<(ObjectId, String, String)> {
        let Some(dd) = &self.edge_node_dropdown else {
            return vec![];
        };
        let Some(tab) = self.active_tab.and_then(|i| self.tabs.get(i)) else {
            return vec![];
        };
        let required = tab
            .edited_edges
            .get(dd.edge_idx)
            .filter(|e| dd.is_target && e.from == Some(tab.node_id))
            .and_then(|e| {
                tab.baseline
                    .ontology()
                    .id_fields(&tab.object_type, tab.baseline.node.schema_name.as_deref())
                    .find(|(label, _)| *label == e.edge_type)
                    .map(|(_, p)| &p.target)
            });
        let snapshot = self.snapshot.read();
        let mut candidates: Vec<_> = snapshot
            .nodes
            .iter()
            .filter(|n| required.is_none_or(|kind| n.object_type == *kind))
            .filter(|n| {
                filter.is_empty()
                    || n.name.to_lowercase().contains(filter)
                    || n.object_type.to_lowercase().contains(filter)
                    || n.id.to_string().contains(filter)
            })
            .collect();
        candidates.sort_by_cached_key(|n| (n.name.to_lowercase(), n.id.to_string()));
        candidates
            .into_iter()
            .take(10)
            .map(|n| (n.id, n.name.clone(), n.object_type.clone()))
            .collect()
    }

    pub(super) fn choose_field(
        &mut self,
        label: &str,
        row: Option<usize>,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.active_tab else { return };
        let row = row.unwrap_or_else(|| {
            self.add_edge_row(cx);
            let tab = &mut self.tabs[index];
            let row = tab.edited_edges.len() - 1;
            tab.edited_edges[row].edge_type = label.into();
            tab.edge_type_entities[row].update(cx, |tf, cx| tf.set_content(label, cx));
            row
        });
        self.tabs[index].active_subtab = SubTab::Edges;
        self.open_edge_dropdown(row, true, window, cx);
    }

    pub(super) fn relationship_fields(&self, index: usize, cx: &Context<Self>) -> Vec<AnyElement> {
        let tab = &self.tabs[index];
        let ontology = tab.baseline.ontology();
        let snap = self.snapshot.read();
        let lookup = |id: &ObjectId| snap.id_to_idx.get(id).map(|i| &snap.nodes[*i]);
        let mut rows = Vec::new();
        for (label, field) in
            ontology.id_fields(&tab.object_type, tab.baseline.node.schema_name.as_deref())
        {
            let edges = tab
                .edited_edges
                .iter()
                .enumerate()
                .filter(|(_, e)| e.from == Some(tab.node_id) && e.edge_type == label);
            let existing = edges
                .clone()
                .find(|(_, e)| field.single || e.to.is_none())
                .map(|(i, _)| i);
            let targets: Vec<_> = edges
                .filter_map(|(_, e)| {
                    e.to.map(|id| (id, lookup(&id).map_or("missing", |n| n.name.as_str())))
                })
                .collect();
            let props = &tab.baseline.node.properties;
            let text = props.get(&field.field).and_then(|v| v.as_str());
            let candidates = snap
                .nodes
                .iter()
                .filter(|n| Some(n.name.as_str()) == text && n.object_type == field.target)
                .map(|n| n.id);
            let review = field.review(text, &targets, candidates);
            let mut row = div()
                .flex()
                .flex_col()
                .px_3()
                .py_1()
                .text_base()
                .child(review);
            if let Some(archive) = field
                .evidence
                .as_ref()
                .and_then(|key| props.get(key))
                .and_then(|v| v.as_str())
            {
                row = row.child(format!("Original evidence: {archive}"));
            }
            let edge_label = label.to_owned();
            row = row.child(
                div()
                    .id(SharedString::from(format!("choose-{label}")))
                    .debug_selector(|| format!("choose-{label}"))
                    .cursor_pointer()
                    .text_color(rgb(0x89b4fa))
                    .child(format!("Choose {} by ID ({label})", field.target))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                            this.choose_field(&edge_label, existing, window, cx)
                        }),
                    ),
            );
            if text.is_some() {
                if field.evidence.is_none() {
                    row = row.child("Declare evidenceField to resolve original text");
                } else {
                    for (id, name) in targets {
                        let confirmed = tab.baseline.confirmations().get(label) == Some(&id);
                        let action = if confirmed {
                            "Undo confirmation"
                        } else {
                            "Confirm and archive original on Save"
                        };
                        let label = label.to_owned();
                        row = row.child(
                            div()
                                .id(SharedString::from(format!("resolve-{label}-{id}")))
                                .debug_selector(|| format!("resolve-{label}"))
                                .cursor_pointer()
                                .text_color(rgb(0x89b4fa))
                                .child(format!("{action}: {name} [{id}]"))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                        let tab = &mut this.tabs[index];
                                        tab.baseline
                                            .confirm_field(&label, (!confirmed).then_some(id));
                                        tab.recompute_dirty();
                                        cx.notify();
                                    }),
                                ),
                        );
                    }
                }
            }
            rows.push(row.into_any_element());
        }
        rows.extend(
            tab.edited_edges
                .iter()
                .filter_map(|edge| tab.inverse_field(edge, &snap)),
        );
        rows
    }
}
