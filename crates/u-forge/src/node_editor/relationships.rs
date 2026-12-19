//! ID fields are views of the existing edge draft, not editable property copies.
use super::NodeEditorPanel;
use gpui::component::button::{Button, ButtonVariants};
use gpui::component::label::Label;
use gpui::component::select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState};
use gpui::{
    AnyElement, Context, DismissEvent, Entity, FocusHandle, Focusable, SharedString, Subscription,
    Window, div, prelude::*, px,
};
use std::collections::HashMap;
use u_forge_core::ObjectId;
use u_forge_graph_view::GraphSnapshot;

#[derive(Clone, Hash, PartialEq, Eq)]
pub(super) enum Target {
    Field(String),
    Edge(usize),
}

#[derive(Clone)]
struct Candidate {
    id: ObjectId,
    kind: SharedString,
    title: SharedString,
}

impl SelectItem for Candidate {
    type Value = ObjectId;
    fn title(&self) -> SharedString {
        self.title.clone()
    }
    fn matches(&self, query: &str) -> bool {
        let query = query.to_lowercase();
        self.title.to_lowercase().contains(&query) || self.id.to_string().contains(&query)
    }
    fn value(&self) -> &ObjectId {
        &self.id
    }
}

type Objects = SearchableVec<Candidate>;
#[derive(Default)]
pub(super) struct ObjectFields {
    fields: HashMap<Target, ObjectField>,
    // Compare once in snapshot order; sort and format only on change.
    source: Vec<(ObjectId, String, String)>,
    choices: Vec<Candidate>,
}

struct ObjectField {
    state: Entity<SelectState<Objects>>,
    trigger: FocusHandle,
    row: Option<usize>,
    required: Option<String>,
    stale: bool,
    _events: [Subscription; 2],
}

impl Target {
    fn required<'a>(&self, tab: &'a super::EditorTab) -> Option<&'a str> {
        match self {
            Target::Edge(i) => tab.target_kind(&tab.edited_edges[*i]),
            Target::Field(label) => tab
                .baseline
                .ontology()
                .id_fields(&tab.object_type, tab.baseline.node.schema_name.as_deref())
                .find(|(key, _)| key == label)
                .map(|(_, p)| p.target.as_str()),
        }
    }
}

impl ObjectFields {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn refresh(&mut self, snap: &GraphSnapshot) {
        if snap
            .nodes
            .iter()
            .map(|n| (n.id, &n.name, &n.object_type))
            .eq(self.source.iter().map(|(id, name, kind)| (*id, name, kind)))
        {
            return;
        }
        self.source = snap
            .nodes
            .iter()
            .map(|n| (n.id, n.name.clone(), n.object_type.clone()))
            .collect();
        let mut sorted = snap.nodes.iter().collect::<Vec<_>>();
        sorted.sort_by_cached_key(|n| (n.name.to_lowercase(), n.id.to_string()));
        let mut titles = sorted
            .iter()
            .map(|n| format!("{} · {}", n.name, n.object_type))
            .collect::<Vec<_>>();
        super::directed::distinguish(
            sorted
                .iter()
                .zip(&mut titles)
                .map(|(n, title)| (n.id.to_string(), title)),
        );
        self.choices = sorted
            .into_iter()
            .zip(titles)
            .map(|(n, title)| Candidate {
                id: n.id,
                kind: n.object_type.clone().into(),
                title: title.into(),
            })
            .collect();
        for field in self.fields.values_mut() {
            field.stale = true;
        }
    }

    pub(super) fn title(&self, id: ObjectId) -> String {
        self.choices
            .iter()
            .find(|c| c.id == id)
            .map_or_else(|| "Missing item".into(), |c| c.title.to_string())
    }

    pub(super) fn select(
        &mut self,
        target: Target,
        row: Option<usize>,
        tab: &super::EditorTab,
        snap: &GraphSnapshot,
        window: &mut Window,
        cx: &mut Context<NodeEditorPanel>,
    ) -> AnyElement {
        let required = target.required(tab);
        let label = match &target {
            Target::Field(label) => {
                format!("Choose {} by ID ({label})", required.unwrap_or("object"))
            }
            Target::Edge(i) => format!("Relationship {} target", i + 1),
        };
        let field = self.fields.entry(target.clone()).or_insert_with(|| {
            let state = cx.new(|cx| {
                SelectState::new(Objects::new(Vec::new()), None, window, cx).searchable(true)
            });
            let trigger = state.focus_handle(cx);
            let confirm = cx.subscribe(&state, move |panel, source, event, cx| {
                if let SelectEvent::Confirm(Some(id)) = event
                    && let Some(field) = panel.object_fields.fields.get(&target)
                    && field.state == source
                {
                    panel.confirm_target(&target, field.row, *id, cx);
                }
                cx.notify();
            });
            let dismiss = cx.subscribe(&state, |_, _, _: &DismissEvent, cx| cx.notify());
            ObjectField {
                state,
                trigger,
                row,
                required: None,
                stale: true,
                _events: [confirm, dismiss],
            }
        });
        field.row = row;
        let edge = row.and_then(|i| tab.edited_edges.get(i));
        let selected = edge.and_then(|e| e.to).filter(|id| {
            snap.id_to_idx
                .get(id)
                .is_some_and(|i| required.is_none_or(|kind| snap.nodes[*i].object_type == kind))
        });
        // Select exposes the list's focus handle while open. Keep that menu's
        // ordering stable through refresh, then reconcile on dismissal.
        if field.trigger == field.state.focus_handle(cx) {
            if field.stale || field.required.as_deref() != required {
                field.stale = false;
                field.required = required.map(str::to_owned);
                let items = self
                    .choices
                    .iter()
                    .filter(|item| required.is_none_or(|kind| item.kind == kind))
                    .cloned()
                    .collect::<Vec<_>>();
                field
                    .state
                    .update(cx, |s, cx| s.set_items(Objects::new(items), window, cx));
            }
            if field.state.read(cx).selected_value().copied() != selected {
                field.state.update(cx, |s, cx| match selected {
                    Some(id) => s.set_selected_value(&id, window, cx),
                    None => s.set_selected_index(None, window, cx),
                });
            }
        }
        let select = Select::new(&field.state);
        let placeholder = edge
            .and_then(|e| e.to)
            .map(|id| self.title(id))
            .unwrap_or_else(|| format!("Choose {}", required.unwrap_or("an item")));
        select
            .accessibility_label(label)
            .placeholder(placeholder)
            .menu_width(px(460.))
            .search_placeholder("Name, type or ID")
            .into_any_element()
    }
}

impl super::EditorTab {
    /// Inverse rows describe the same edge and are edited at the source.
    pub(super) fn inverse_field(
        &self,
        edge: &super::EditableEdge,
        snap: &GraphSnapshot,
        objects: &ObjectFields,
        cx: &Context<NodeEditorPanel>,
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
                .id(format!("inverse-{}-{}", pair.inverse, source.id))
                .flex()
                .flex_none()
                .flex_wrap()
                .gap_x_2()
                .items_center()
                .child(pair.inverse.clone())
                .child(NodeEditorPanel::entity_link(
                    source.id,
                    objects.title(source.id),
                    cx,
                ))
                .into_any_element(),
        )
    }
    pub(super) fn target_kind(&self, edge: &super::EditableEdge) -> Option<&str> {
        if edge.from != Some(self.node_id) {
            return None;
        }
        self.baseline
            .ontology()
            .id_fields(&self.object_type, self.baseline.node.schema_name.as_deref())
            .find(|(label, _)| *label == edge.edge_type)
            .map(|(_, p)| p.target.as_str())
    }
}

impl NodeEditorPanel {
    pub(super) fn entity_link(id: ObjectId, title: String, cx: &Context<Self>) -> Button {
        Button::new(format!("open-related-{id}"))
            .link()
            .max_w_full()
            .accessibility_label(format!("Open {title} in Details"))
            .tooltip(format!("Open {title} in Details"))
            .child(Label::new(title).min_w_0().whitespace_normal())
            .on_click(cx.listener(move |panel, _, window, cx| panel.follow_link(id, window, cx)))
    }

    fn confirm_target(
        &mut self,
        target: &Target,
        row: Option<usize>,
        id: ObjectId,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.active_tab else { return };
        let tab = &self.tabs[index];
        let required = target.required(tab);
        let name = {
            let snap = self.snapshot.read();
            let Some(node) = snap.id_to_idx.get(&id).and_then(|i| snap.nodes.get(*i)) else {
                return;
            };
            if required.is_some_and(|kind| node.object_type != kind) {
                return;
            }
            node.name.clone()
        };
        let i = match (row, target) {
            (Some(i), _) => i,
            (None, Target::Field(label)) => {
                self.add_edge_row(cx);
                let tab = &mut self.tabs[index];
                let i = tab.edited_edges.len() - 1;
                tab.edited_edges[i].edge_type.clone_from(label);
                tab.edge_type_entities[i].update(cx, |tf, cx| tf.set_content(label, cx));
                i
            }
            _ => return,
        };
        let tab = &mut self.tabs[index];
        tab.edited_edges[i].to = Some(id);
        tab.edited_edges[i].to_name = name;
        tab.recompute_dirty();
    }

    pub(super) fn relationship_fields(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let tab = &self.tabs[index];
        let ontology = tab.baseline.ontology();
        let snap = self.snapshot.read();
        let mut rows = Vec::new();
        let mut fields = ontology
            .id_fields(&tab.object_type, tab.baseline.node.schema_name.as_deref())
            .peekable();
        if fields.peek().is_some() || !tab.edited_edges.is_empty() {
            self.object_fields.refresh(&snap);
        }
        for (label, field) in fields {
            let edges = tab
                .edited_edges
                .iter()
                .enumerate()
                .filter(|(_, e)| e.from == Some(tab.node_id) && e.edge_type == label);
            let existing = edges
                .clone()
                .find(|(_, e)| field.single || e.to.is_none())
                .map(|(i, _)| i);
            let targets: Vec<_> = edges.filter_map(|(_, e)| e.to).collect();
            let props = &tab.baseline.node.properties;
            let text = props.get(&field.field).and_then(|v| v.as_str());
            let mut row = div()
                .id(format!("relationship-field-{label}"))
                .flex()
                .flex_col()
                .flex_none()
                .gap_1()
                .px_3()
                .py_1()
                .text_base()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .child(Label::new(format!(
                            "{} · {}",
                            field.field,
                            tab.visibility(&field.field)
                        )))
                        .children(tab.visibility_control(&field.field, cx)),
                );
            if let Some(text) = text {
                let matches = snap
                    .nodes
                    .iter()
                    .filter(|n| n.name == text && n.object_type == field.target)
                    .map(|n| n.id)
                    .collect::<Vec<_>>();
                let status = match matches.as_slice() {
                    [] => "no name match",
                    [id] if targets.contains(id) => "matches the linked item",
                    [_] if !targets.is_empty() => "matches a different item",
                    [_] => "name match",
                    _ => "multiple name matches",
                };
                let mut original = div()
                    .id("original-text")
                    .flex()
                    .flex_wrap()
                    .gap_x_2()
                    .items_center()
                    .child(
                        Label::new(format!("Original text: “{text}” · {status}"))
                            .whitespace_normal(),
                    );
                for id in matches.into_iter().filter(|id| !targets.contains(id)) {
                    original =
                        original.child(Self::entity_link(id, self.object_fields.title(id), cx));
                }
                row = row.child(original);
            }
            if let Some(evidence) = field.evidence.as_deref() {
                let archive = props.get(evidence).and_then(|v| v.as_str());
                let visibility = tab.visibility(evidence);
                let mut evidence_row = div()
                    .id("original-evidence")
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_2()
                    .child(format!("Original evidence · {visibility}"))
                    .children(tab.visibility_control(evidence, cx));
                if let Some(archive) = archive {
                    // A saved resolution archives the source text and prior edges.
                    // Show the text and destinations; keep the exact record copyable.
                    #[derive(serde::Deserialize)]
                    struct Archive {
                        text: String,
                        #[serde(rename = "originalEdges")]
                        edges: Vec<u_forge_core::Edge>,
                    }
                    if let Ok(record) = serde_json::from_str::<Archive>(archive) {
                        evidence_row =
                            evidence_row.child(Label::new(record.text).whitespace_normal());
                        for edge in record.edges {
                            evidence_row = if snap.id_to_idx.contains_key(&edge.to) {
                                evidence_row.child(Self::entity_link(
                                    edge.to,
                                    self.object_fields.title(edge.to),
                                    cx,
                                ))
                            } else {
                                evidence_row.child("Missing original item")
                            };
                        }
                    } else {
                        evidence_row =
                            evidence_row.child(Label::new(archive.to_owned()).whitespace_normal());
                    }
                    let archive = archive.to_owned();
                    evidence_row = evidence_row.child(
                        Button::new("copy-evidence")
                            .link()
                            .label("Copy original evidence")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    archive.clone(),
                                ))
                            }),
                    );
                } else {
                    evidence_row = evidence_row.child("Not archived yet");
                }
                row = row.child(evidence_row);
            }
            row = row.child(self.object_fields.select(
                Target::Field(label.to_owned()),
                existing,
                tab,
                &snap,
                window,
                cx,
            ));
            for id in targets {
                let target = self.object_fields.title(id);
                let mut linked = div().flex().flex_wrap().items_center().gap_x_3();
                if snap.id_to_idx.contains_key(&id) {
                    linked = linked.child(Self::entity_link(id, target.clone(), cx));
                } else {
                    linked = linked.child("Missing linked item");
                }
                if text.is_some() && field.evidence.is_some() {
                    let confirmed = tab.baseline.confirmations().get(label) == Some(&id);
                    let action = if confirmed {
                        "Undo confirmation"
                    } else {
                        "Confirm and archive original on Save"
                    };
                    let label = label.to_owned();
                    linked = linked.child(
                        Button::new(SharedString::from(format!("resolve-{label}-{id}")))
                            .link()
                            .max_w_full()
                            .child(Label::new(action).min_w_0().whitespace_normal())
                            .accessibility_label(format!("{action}: {target}"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let tab = &mut this.tabs[index];
                                tab.baseline
                                    .confirm_field(&label, (!confirmed).then_some(id));
                                tab.recompute_dirty();
                                cx.notify();
                            })),
                    );
                }
                row = row.child(linked);
            }
            if text.is_some() && field.evidence.is_none() {
                row = row.child("Declare evidenceField to resolve original text");
            }
            rows.push(row.into_any_element());
        }
        rows.extend(
            tab.edited_edges
                .iter()
                .filter_map(|edge| tab.inverse_field(edge, &snap, &self.object_fields, cx)),
        );
        rows
    }
}
