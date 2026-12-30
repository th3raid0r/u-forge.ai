mod directed;
#[cfg(test)]
mod dirty_tests;
pub(crate) mod field_spec;
mod items;
#[cfg(test)]
#[path = "../../../u-forge-core/tests/support/quantity.rs"]
mod quantity;
mod relationships;
mod render;

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    Context, Entity, FocusHandle, Focusable, Pixels, ScrollHandle, Subscription, prelude::*,
};
use parking_lot::RwLock;
use u_forge_core::{
    Edge, EdgeEdit, EditError, EditReceipt, GraphEdit, KnowledgeGraph, ObjectId, ObjectMetadata,
    PropertyType, queue::CancellationToken,
};
use u_forge_graph_view::GraphSnapshot;

use crate::editable::{TextChanged, TextFieldView};
use crate::selection_model::SelectionModel;

pub(crate) use field_spec::{EditableEdge, EditorTab};

/// Keep each Base input with its subscription as rows move. Non-string
/// entries have no input but still occupy their original JSON index.
struct ArrayItem {
    field: Entity<TextFieldView>,
    _change: Subscription,
}

impl ArrayItem {
    fn new(key: String, text: &str, cx: &mut Context<NodeEditorPanel>) -> Self {
        let field = cx.new(|cx| {
            // Base's single-line input strips these separators on mount.
            let multiline = text.contains(['\n', '\r', '\t']);
            let mut field = TextFieldView::new(multiline, "", cx);
            field.set_content(text, cx);
            field
        });
        let change = cx.subscribe(&field, move |panel, field, change: &TextChanged, cx| {
            // A preceding row may have been removed since this input mounted.
            if let Some(tab) = panel.active_tab.and_then(|i| panel.tabs.get_mut(i))
                && let Some(items) = tab.array_fields.get(&key)
                && let Some(index) = items
                    .iter()
                    .position(|row| row.as_ref().is_some_and(|row| row.field == field))
                && let Some(value) = tab
                    .edited_values
                    .get_mut(&key)
                    .and_then(|v| v.get_mut(index))
            {
                *value = serde_json::Value::String(change.0.clone());
                tab.recompute_dirty();
                cx.notify();
            }
        });
        Self {
            field,
            _change: change,
        }
    }
}

pub(crate) struct CloseDirtyTabRequested(pub usize);
impl gpui::EventEmitter<CloseDirtyTabRequested> for NodeEditorPanel {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorSaveFailureStage {
    SchemaValidation,
    Conflict,
    Persistence,
}

impl EditorSaveFailureStage {
    fn label(self) -> &'static str {
        match self {
            Self::SchemaValidation => "schema validation",
            Self::Conflict => "conflict detection",
            Self::Persistence => "persistence",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EditorSaveFailure {
    node_id: ObjectId,
    node_name: String,
    stage: EditorSaveFailureStage,
    message: String,
}

impl EditorSaveFailure {
    fn user_message(&self) -> String {
        let reason = format!("{} ({})", self.message, self.stage.label());
        if self.node_name.trim().is_empty() {
            format!("Cannot save: {reason}\nItem ID: {}", self.node_id)
        } else {
            format!("Cannot save \"{}\": {reason}", self.node_name)
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct EditorSaveResult {
    pub(crate) saved_ids: Vec<ObjectId>,
    pub(crate) group_assignments: Vec<(ObjectId, String)>,
    // Membership is written after graph commit, independently of tab validation.
    pub(crate) group_save_error: Option<&'static str>,
    failures: Vec<EditorSaveFailure>,
}

impl EditorSaveResult {
    pub(crate) fn has_failures(&self) -> bool {
        !self.failures.is_empty()
    }

    pub(crate) fn failures_still_current(&self, editor: &NodeEditorPanel) -> bool {
        self.failures.iter().all(|failure| {
            editor.tabs.iter().any(|tab| {
                tab.node_id == failure.node_id && tab.save_error.as_ref() == Some(&failure.message)
            })
        })
    }

    pub(crate) fn user_diagnostic(&self) -> Option<String> {
        // The status bar shows the first line and keeps each cause in the tooltip.
        let mut summary = match (self.saved_ids.len(), self.failures.len()) {
            (0, 0) => return None,
            (saved, 0) => format!("{saved} saved"),
            (0, unsaved) => format!("{unsaved} unsaved"),
            (saved, unsaved) => format!("{saved} saved · {unsaved} unsaved"),
        };
        if let Some(error) = self.group_save_error {
            summary = format!("{error} · {summary}");
        }
        for failure in &self.failures {
            summary.push('\n');
            summary.push_str(&failure.user_message());
        }
        Some(summary)
    }
}

// ── Node editor panel ─────────────────────────────────────────────────────────

type EnumField = (
    Entity<gpui::component::select::SelectState<Vec<String>>>,
    Subscription,
);

/// Editor panel with browser-style tabs for editing nodes.
///
/// Observes `SelectionModel` and opens tabs as nodes are selected.
pub(crate) struct NodeEditorPanel {
    pub(crate) focus: FocusHandle,
    pub(crate) tabs: Vec<EditorTab>,
    avatars: Entity<crate::avatar::Avatars>,
    avatar_browse: crate::path_picker::BrowseRequest,
    pub(crate) active_tab: Option<usize>,
    /// Keeps the active tab visible when tabs are opened, selected, or moved.
    tab_bar_scroll: ScrollHandle,
    /// One popup at a time: tab actions or a property visibility choice.
    tab_context_menu: Option<crate::ui::popup::Popup>,
    _selection: Entity<SelectionModel>,
    pub(crate) snapshot: Arc<RwLock<GraphSnapshot>>,
    pub(crate) graph: Arc<KnowledgeGraph>,
    enum_fields: HashMap<String, EnumField>,
    /// Measured panel size in pixels, updated each frame via canvas measurement.
    pub(crate) panel_size: gpui::Size<Pixels>,
    /// Subscriptions to text field changes — kept alive so events fire.
    _field_subs: Vec<Subscription>,
    _selection_sub: Subscription,
    /// Active inline-add text field for array fields: (field_key, entity, subscription).
    pub(crate) array_add_field: Option<(String, Entity<TextFieldView>, Subscription)>,

    // ── Edge editing state ────────────────────────────────────────────────
    object_fields: relationships::ObjectFields,
    /// Subscriptions to edge-type text field changes (per active tab).
    _edge_type_subs: Vec<Subscription>,
}

impl NodeEditorPanel {
    pub(crate) fn new(
        snapshot: Arc<RwLock<GraphSnapshot>>,
        selection: Entity<SelectionModel>,
        graph: Arc<KnowledgeGraph>,
        avatars: Entity<crate::avatar::Avatars>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&avatars, |_, _, cx| cx.notify()).detach();
        let sub = cx.observe(&selection, |this: &mut Self, sel, cx| {
            let selected_id = sel.read(cx).selected_node_id;
            if let Some(node_id) = selected_id {
                this.array_add_field = None;
                this.open_or_focus_tab(node_id, cx);
            }
            cx.notify();
        });
        Self {
            focus: cx.focus_handle(),
            tabs: Vec::new(),
            avatars,
            avatar_browse: Default::default(),
            active_tab: None,
            tab_bar_scroll: ScrollHandle::new(),
            tab_context_menu: None,
            _selection: selection,
            snapshot,
            graph,
            enum_fields: HashMap::new(),
            panel_size: gpui::Size {
                width: gpui::px(900.0),
                height: gpui::px(400.0),
            },
            _field_subs: Vec::new(),
            _selection_sub: sub,
            array_add_field: None,
            object_fields: Default::default(),
            _edge_type_subs: Vec::new(),
        }
    }

    // ── Tab lifecycle ─────────────────────────────────────────────────────

    /// Open a tab for the given node, or focus the existing one.
    pub(crate) fn open_or_focus_tab(&mut self, node_id: ObjectId, cx: &mut Context<Self>) {
        // Already open?
        if let Some(idx) = self.tabs.iter().position(|t| t.node_id == node_id) {
            self.activate_tab(idx, cx);
            return;
        }

        match self.graph.begin_patch(node_id) {
            Ok(edit) => self.open_edit(edit, None, cx),
            Err(error) => tracing::warn!(%node_id, %error, "Cannot open Details"),
        }
    }

    /// Following a link must leave the source tab (even a clean preview)
    /// available for the return trip. Reuse existing drafts by identity.
    fn follow_link(&mut self, id: ObjectId, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let index = if let Some(index) = self.tabs.iter().position(|tab| tab.node_id == id) {
            index
        } else {
            let Ok(edit) = self.graph.begin_patch(id) else {
                if let Some(index) = self.active_tab {
                    self.tabs[index].relationship_notice =
                        Some("Cannot open the linked item. It may have been removed.".into());
                    cx.notify();
                }
                return;
            };
            self.tabs
                .push(Self::make_tab(edit, &self.build_node_name_map(), None, cx));
            self.tabs.len() - 1
        };
        self.activate_tab(index, cx);
        window.focus(&self.focus, cx);
    }

    pub(crate) fn open_new_draft(
        &mut self,
        meta: ObjectMetadata,
        group: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.open_edit(self.graph.begin_create(meta), group, cx);
    }

    fn make_tab(
        edit: GraphEdit,
        name_map: &HashMap<ObjectId, String>,
        previous: Option<&EditorTab>,
        cx: &mut Context<Self>,
    ) -> EditorTab {
        // Keep focus on mounted fields when the same form receives new values.
        let previous = previous.filter(|tab| {
            std::ptr::eq(tab.baseline.ontology(), edit.ontology())
                && tab.object_type == edit.node.object_type
                && tab.baseline.node.schema_name == edit.node.schema_name
        });
        let mut new_tab = EditorTab::from_edit(edit);
        let mut db_edges: Vec<_> = new_tab
            .baseline
            .original()
            .into_iter()
            .flat_map(|snapshot| snapshot.edges().values())
            .filter(|edge| {
                !edge.is_anchored() && !directed::exact(&new_tab.baseline, edge.edge_type.as_str())
            })
            .collect();
        db_edges.sort_by_key(|edge| edge.created_at);

        let edited_edges: Vec<EditableEdge> = db_edges
            .iter()
            .map(|e| EditableEdge::from_edge(e, name_map))
            .collect();

        // Create text field entities for edge type strings.
        let edge_type_entities: Vec<Entity<TextFieldView>> = edited_edges
            .iter()
            .map(|ee| {
                let et = ee.edge_type.clone();
                cx.new(|cx| {
                    let mut tf = TextFieldView::new(false, "relationship type", cx);
                    tf.set_content(&et, cx);
                    tf
                })
            })
            .collect();

        // ── Create text field entities for property fields ────────────────

        let specs = new_tab.field_specs();
        let edited_values = &new_tab.edited_values;

        for spec in &specs {
            match &spec.field_kind {
                PropertyType::Array(kind) if new_tab.uses_item_form(&spec.key, kind) => continue,
                PropertyType::Array(_) => {
                    let items = edited_values
                        .get(&spec.key)
                        .and_then(|value| value.as_array())
                        .into_iter()
                        .flatten()
                        .map(|v| v.as_str().map(|s| ArrayItem::new(spec.key.clone(), s, cx)))
                        .collect();
                    new_tab.array_fields.insert(spec.key.clone(), items);
                }
                PropertyType::Text
                | PropertyType::String
                | PropertyType::Number
                | PropertyType::Reference(_)
                | PropertyType::Object(_) => {
                    let multiline = spec.multiline;
                    let placeholder = spec.label.clone();
                    let key = spec.key.clone();
                    let value = edited_values
                        .get(&key)
                        .map(|v| match v {
                            serde_json::Value::String(s) => s.clone(),
                            other => other.to_string(),
                        })
                        .unwrap_or_default();
                    let entity = previous
                        .and_then(|tab| tab.field_entities.get(&key))
                        .cloned()
                        .unwrap_or_else(|| {
                            cx.new(|cx| TextFieldView::new(multiline, &placeholder, cx))
                        });
                    if entity.read(cx).value(cx).as_ref() != value {
                        entity.update(cx, |field, cx| field.set_content(&value, cx));
                    }
                    new_tab.field_entities.insert(key, entity);
                }
                _ => {}
            }
        }

        new_tab.edited_edges = edited_edges;
        new_tab.edge_type_entities = edge_type_entities;

        new_tab
    }

    fn open_edit(&mut self, edit: GraphEdit, group: Option<String>, cx: &mut Context<Self>) {
        self.tab_context_menu = None;
        let mut new_tab = Self::make_tab(edit, &self.build_node_name_map(), None, cx);
        new_tab.draft_group = group;

        // Replace the first unpinned non-dirty tab, or append.
        if let Some(idx) = self.tabs.iter().position(|t| !t.pinned && !t.dirty) {
            self.tabs[idx] = new_tab;
            self.active_tab = Some(idx);
        } else {
            self.tabs.push(new_tab);
            self.active_tab = Some(self.tabs.len() - 1);
        }

        self.reveal_active_tab();
        self.rebuild_field_subscriptions(cx);
    }

    pub(crate) fn activate_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        self.active_tab = Some(index);
        self.tabs[index].relationship_notice = None;
        self.tab_context_menu = None;
        self.array_add_field = None;
        self.reveal_active_tab();
        self.rebuild_field_subscriptions(cx);
        cx.notify();
    }

    /// Close a tab by index.
    pub(crate) fn close_tab(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx >= self.tabs.len() {
            return;
        }
        self.array_add_field = None;
        self.tab_context_menu = None;
        self.tabs.remove(idx);
        if self.tabs.is_empty() {
            self.active_tab = None;
        } else if let Some(active) = self.active_tab {
            if active >= self.tabs.len() {
                self.active_tab = Some(self.tabs.len() - 1);
            } else if active > idx {
                self.active_tab = Some(active - 1);
            }
        }
        self.reveal_active_tab();
        self.rebuild_field_subscriptions(cx);
        cx.notify();
    }

    pub(crate) fn activate_relative_tab(&mut self, previous: bool, cx: &mut Context<Self>) {
        let Some(active) = self.active_tab else {
            return;
        };
        let Some(next) = relative_tab_index(active, self.tabs.len(), previous) else {
            return;
        };
        self.activate_tab(next, cx);
    }

    pub(crate) fn move_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from >= self.tabs.len() || to >= self.tabs.len() || from == to {
            return;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active_tab = self
            .active_tab
            .map(|active| remap_index_after_move(active, from, to));
        self.tab_context_menu = None;
        self.array_add_field = None;
        self.reveal_active_tab();
        self.rebuild_field_subscriptions(cx);
        cx.notify();
    }

    fn reveal_active_tab(&self) {
        if let Some(active) = self.active_tab {
            self.tab_bar_scroll.scroll_to_item(active);
        }
    }

    /// Structural builds supply fresh patches for open tabs off-thread.
    /// Recheck dirtiness at publication: a draft may have started meanwhile.
    pub(crate) fn refresh_clean_tabs(
        &mut self,
        mut patches: HashMap<ObjectId, GraphEdit>,
        cx: &mut Context<Self>,
    ) {
        let mut active_changed = false;
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            if tab.dirty {
                continue;
            }
            let Some(edit) = patches.remove(&tab.node_id) else {
                continue;
            };
            let Some(current) = edit.original() else {
                continue;
            };
            // A schema activation can change the controls (including reset-only
            // choices after Clear Schema) without changing a single edge.
            if std::ptr::eq(tab.baseline.ontology(), edit.ontology())
                && tab.baseline.original().is_some_and(|old| {
                    old.node() == current.node() && old.edges() == current.edges()
                })
            {
                tab.peer_edges = None;
                continue;
            }
            let names = {
                let snapshot = self.snapshot.read();
                current
                    .edges()
                    .values()
                    .flat_map(|edge| [edge.from, edge.to])
                    .filter_map(|id| {
                        snapshot
                            .id_to_idx
                            .get(&id)
                            .map(|i| (id, snapshot.nodes[*i].name.clone()))
                    })
                    .collect()
            };
            tab.refresh(edit, &names, cx);
            active_changed |= self.active_tab == Some(index);
        }
        if active_changed {
            self.rebuild_field_subscriptions(cx);
        }
    }

    /// A cascade can refresh clean previews, but never rebase a dirty draft.
    pub(crate) fn remove_stale_edge_refs(&mut self, deleted_id: ObjectId, cx: &mut Context<Self>) {
        let names = self.build_node_name_map();
        for tab in &mut self.tabs {
            if !tab.dirty
                && tab.baseline.original().is_some_and(|snapshot| {
                    snapshot
                        .edges()
                        .keys()
                        .any(|key| key.from == deleted_id || key.to == deleted_id)
                })
                && let Ok(edit) = self.graph.begin_patch(tab.node_id)
            {
                tab.refresh(edit, &names, cx);
            }
        }
        self.rebuild_field_subscriptions(cx);
    }

    pub(crate) fn save_dirty_tabs(&mut self, cx: &mut Context<Self>) -> EditorSaveResult {
        self.save_tabs(None, cx)
    }

    pub(crate) fn save_active_tab(&mut self, cx: &mut Context<Self>) -> EditorSaveResult {
        self.active_tab
            .map_or_else(EditorSaveResult::default, |index| self.save_tab(index, cx))
    }

    pub(crate) fn save_tab(&mut self, index: usize, cx: &mut Context<Self>) -> EditorSaveResult {
        self.save_tabs(Some(index), cx)
    }

    pub(crate) fn save_and_close_tab(
        &mut self,
        index: usize,
        cx: &mut Context<Self>,
    ) -> EditorSaveResult {
        let result = self.save_tab(index, cx);
        if !result.has_failures() && self.tabs.get(index).is_some_and(|tab| !tab.dirty) {
            self.close_tab(index, cx);
        }
        result
    }

    fn save_tabs(&mut self, target: Option<usize>, cx: &mut Context<Self>) -> EditorSaveResult {
        let mut result = EditorSaveResult::default();

        let mut affected = std::collections::HashSet::new();
        let mut names = None;
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            if !tab.dirty || target.is_some_and(|target| target != index) {
                continue;
            }
            if tab.relationship.is_some() {
                let failure = EditorSaveFailure {
                    node_id: tab.node_id,
                    node_name: tab.name.clone(),
                    stage: EditorSaveFailureStage::SchemaValidation,
                    message: "Stage or cancel the open relationship before saving".into(),
                };
                tab.save_error = Some(failure.message.clone());
                result.failures.push(failure);
                continue;
            }
            match persist_editor_values(
                &self.graph,
                &tab.baseline,
                &tab.edited_values,
                &tab.edited_edges,
            ) {
                Ok(receipt) => {
                    affected.extend(
                        receipt
                            .affected_ids
                            .into_iter()
                            .filter(|id| *id != tab.node_id),
                    );
                    result.saved_ids.push(tab.node_id);
                    if let Some(group) = tab.draft_group.take() {
                        result.group_assignments.push((tab.node_id, group));
                    }
                    let names = names.get_or_insert_with(|| {
                        self.snapshot
                            .read()
                            .nodes
                            .iter()
                            .map(|n| (n.id, n.name.clone()))
                            .collect::<HashMap<_, _>>()
                    });
                    names.insert(tab.node_id, receipt.committed.node().name.clone());
                    tab.refresh(receipt.committed.patch(), names, cx);
                }
                Err(failure) => {
                    tab.save_error = Some(failure.message.clone());
                    result.failures.push(failure);
                }
            }
        }
        // Another pinned tab can be selected before the subscriber publishes.
        let patches = self
            .tabs
            .iter_mut()
            .filter(|tab| affected.contains(&tab.node_id))
            .filter_map(|tab| {
                let edit = self.graph.begin_patch(tab.node_id).ok()?;
                if tab.dirty {
                    tab.peer_edges = edit.original().map(|snapshot| snapshot.edges().clone());
                    return None;
                }
                Some((tab.node_id, edit))
            })
            .collect();
        self.refresh_clean_tabs(patches, cx);
        cx.notify();
        self.rebuild_field_subscriptions(cx);
        result
    }

    pub(crate) fn has_dirty_tabs(&self) -> bool {
        self.tabs.iter().any(|t| t.dirty)
    }

    // ── Array editing ─────────────────────────────────────────────────────

    fn remove_array_item(&mut self, key: &str, index: usize, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab.and_then(|i| self.tabs.get_mut(i))
            && let Some(items) = tab.array_fields.get_mut(key)
            && let Some(values) = tab
                .edited_values
                .get_mut(key)
                .and_then(|v| v.as_array_mut())
            && index < values.len()
            && index < items.len()
        {
            items.remove(index);
            values.remove(index);
            tab.recompute_dirty();
            cx.notify();
        }
    }

    /// Commit the inline array-add text field: push its content into the array
    /// and close the inline editor.
    pub(crate) fn commit_array_add(&mut self, cx: &mut Context<Self>) {
        if let Some((key, entity, _sub)) = self.array_add_field.take() {
            let text = entity.read(cx).value(cx).trim().to_string();
            if !text.is_empty()
                && let Some(tab_idx) = self.active_tab
                && let Some(tab) = self.tabs.get_mut(tab_idx)
            {
                let arr = tab
                    .edited_values
                    .entry(key.clone())
                    .or_insert_with(|| serde_json::Value::Array(Vec::new()));
                if let Some(a) = arr.as_array_mut() {
                    tab.array_fields
                        .entry(key.clone())
                        .or_default()
                        .push(Some(ArrayItem::new(key, &text, cx)));
                    a.push(serde_json::Value::String(text));
                }
                tab.recompute_dirty();
            }
            cx.notify();
        }
    }

    // ── Edge editing helpers ──────────────────────────────────────────────

    /// Add a new edge row to the active tab, pre-populated with the current node as source.
    pub(crate) fn add_edge_row(&mut self, cx: &mut Context<Self>) {
        if let Some(tab_idx) = self.active_tab
            && let Some(tab) = self.tabs.get_mut(tab_idx)
        {
            let node_id = tab.node_id;
            let node_name = tab.name.clone();
            let mut edge = EditableEdge::empty();
            edge.from = Some(node_id);
            edge.from_name = node_name;
            tab.edited_edges.push(edge);
            let entity = cx.new(|cx| TextFieldView::new(false, "relationship type", cx));
            tab.edge_type_entities.push(entity);
            tab.recompute_dirty();
        }
        self.rebuild_edge_type_subscriptions(cx);
        cx.notify();
    }

    /// Remove an edge row from the active tab by index.
    pub(crate) fn remove_edge_row(&mut self, edge_idx: usize, cx: &mut Context<Self>) {
        self.object_fields.clear();
        if let Some(tab_idx) = self.active_tab
            && let Some(tab) = self.tabs.get_mut(tab_idx)
        {
            if edge_idx < tab.edited_edges.len() {
                tab.edited_edges.remove(edge_idx);
            }
            if edge_idx < tab.edge_type_entities.len() {
                tab.edge_type_entities.remove(edge_idx);
            }
            tab.recompute_dirty();
        }
        self.rebuild_edge_type_subscriptions(cx);
        cx.notify();
    }

    // ── Subscription management ───────────────────────────────────────────

    /// Rebuild property-field text change subscriptions for the active tab.
    fn rebuild_field_subscriptions(&mut self, cx: &mut Context<Self>) {
        self.enum_fields.clear();
        self.object_fields.clear();
        self._field_subs.clear();
        if let Some(tab_idx) = self.active_tab
            && let Some(tab) = self.tabs.get(tab_idx)
        {
            for (key, entity) in &tab.field_entities {
                let key: String = key.clone();
                let sub = cx.subscribe(
                    entity,
                    move |this: &mut Self, _tf, event: &TextChanged, cx| {
                        if let Some(tab_idx) = this.active_tab
                            && let Some(tab) = this.tabs.get_mut(tab_idx)
                        {
                            tab.edited_values
                                .insert(key.clone(), serde_json::Value::String(event.0.clone()));
                            if key == "name" {
                                tab.name = event.0.clone();
                            }
                            tab.recompute_dirty();
                            cx.notify();
                        }
                    },
                );
                self._field_subs.push(sub);
            }
        }
        self.rebuild_edge_type_subscriptions(cx);
    }

    /// Rebuild edge-type text field subscriptions for the active tab.
    fn rebuild_edge_type_subscriptions(&mut self, cx: &mut Context<Self>) {
        self._edge_type_subs.clear();
        if let Some(tab_idx) = self.active_tab
            && let Some(tab) = self.tabs.get(tab_idx)
        {
            for (i, entity) in tab.edge_type_entities.iter().enumerate() {
                let sub = cx.subscribe(
                    entity,
                    move |this: &mut Self, _tf, event: &TextChanged, cx| {
                        if let Some(tab_idx) = this.active_tab
                            && let Some(tab) = this.tabs.get_mut(tab_idx)
                        {
                            if let Some(edge) = tab.edited_edges.get_mut(i) {
                                edge.edge_type = event.0.clone();
                            }
                            tab.recompute_dirty();
                            cx.notify();
                        }
                    },
                );
                self._edge_type_subs.push(sub);
            }
        }
    }

    // ── Utility ───────────────────────────────────────────────────────────

    /// Build a map of ObjectId → display name from the shared snapshot.
    ///
    /// Used when converting `Edge` records into `EditableEdge` with cached names.
    fn build_node_name_map(&self) -> HashMap<ObjectId, String> {
        let snap = self.snapshot.read();
        snap.nodes.iter().map(|n| (n.id, n.name.clone())).collect()
    }
}

impl EditorTab {
    fn refresh(
        &mut self,
        edit: GraphEdit,
        names: &HashMap<ObjectId, String>,
        cx: &mut Context<NodeEditorPanel>,
    ) {
        let mut fresh = NodeEditorPanel::make_tab(edit, names, Some(self), cx);
        fresh.pinned = self.pinned;
        fresh.active_subtab = self.active_subtab;
        fresh.browser.filter = self.browser.filter.take();
        fresh.browser.scroll = self.browser.scroll.clone();
        fresh.current_page = self.current_page;
        *self = fresh;
    }
}

fn persist_editor_values(
    graph: &KnowledgeGraph,
    baseline: &GraphEdit,
    edited_values: &HashMap<String, serde_json::Value>,
    rows: &[EditableEdge],
) -> Result<EditReceipt, EditorSaveFailure> {
    let mut edit = baseline.clone();
    let metadata = &mut edit.node;
    metadata.name = edited_values
        .get("name")
        .and_then(|value| value.as_str())
        .unwrap_or(&metadata.name)
        .to_string();

    let invalid = |message| EditorSaveFailure {
        node_id: metadata.id,
        node_name: metadata.name.clone(),
        stage: EditorSaveFailureStage::SchemaValidation,
        message,
    };
    let mut problems = Vec::new();
    if metadata.name.trim().is_empty() {
        problems.push("Enter a name".to_string());
    }
    let original = baseline.original().map(|s| s.edges());
    let mut seen = std::collections::HashSet::new();
    for (index, row) in rows.iter().enumerate() {
        let number = index + 1;
        let Some(key) = row.key() else {
            let mut missing = Vec::new();
            if row.from.is_none() {
                missing.push("source");
            }
            if row.edge_type.trim().is_empty() {
                missing.push("type");
            }
            if row.to.is_none() {
                missing.push("target");
            }
            problems.push(format!(
                "Relationship {number}: fill in {} or remove the row",
                missing.join(", ")
            ));
            continue;
        };
        if directed::exact(baseline, key.edge_type.as_str()) {
            problems.push(format!(
                "Relationship {number}: use the directed relationship panel for this type"
            ));
        } else if !seen.insert(key.clone()) {
            problems.push(format!(
                "Relationship {number}: change or remove the duplicate row"
            ));
        } else if key.from != metadata.id && key.to != metadata.id {
            problems.push(format!(
                "Relationship {number}: select this item as source or target"
            ));
        } else if row.original_key.as_ref() != Some(&key) {
            if original
                .and_then(|edges| edges.get(&key))
                .is_some_and(|edge| !edge.metadata.is_empty())
            {
                problems.push(format!(
                    "Relationship {number}: cannot overwrite a relationship with saved fields"
                ));
                continue;
            }
            let edge = match &row.original_key {
                Some(source) => Edge {
                    from: key.from,
                    to: key.to,
                    edge_type: key.edge_type,
                    ..original.expect("persisted row has a baseline")[source].clone()
                },
                None => Edge::new(key.from, key.to, key.edge_type),
            };
            edit.edges.push(EdgeEdit::Put(edge));
        }
    }
    if !problems.is_empty() {
        return Err(invalid(problems.join("; ")));
    }
    if let Some(edges) = original {
        edit.edges.extend(
            edges
                .keys()
                .filter(|key| {
                    !key.is_anchored()
                        && !directed::exact(baseline, key.edge_type.as_str())
                        && !seen.contains(*key)
                })
                .cloned()
                .map(EdgeEdit::Remove),
        );
    }

    // Preserve authored properties not represented by a control.
    let mut properties = metadata.properties.as_object().cloned().unwrap_or_default();
    let schema = baseline
        .ontology()
        .object(&metadata.object_type, metadata.schema_name.as_deref());
    for (key, value) in edited_values {
        // A reverted control must not create a property on an unrelated save.
        // Required fields distinguish absent from explicitly empty (including tags: []).
        let required = schema
            .as_ref()
            .is_some_and(|s| s.definition.required_properties.contains(key));
        if key == "name"
            || (!required
                && properties.get(key).is_none_or(serde_json::Value::is_null)
                && field_spec::is_empty_control(key, value))
        {
            continue;
        }
        if !required && key == "description" && value.as_str().is_some_and(str::is_empty) {
            if properties.get(key).is_some_and(|old| old != value) {
                properties.remove(key);
            }
            continue;
        }
        properties.insert(key.clone(), value.clone());
    }

    let issues = baseline.ontology().preflight_properties(
        &metadata.object_type,
        metadata.schema_name.as_deref(),
        &mut properties,
    );
    if !issues.is_empty() {
        return Err(EditorSaveFailure {
            node_id: metadata.id,
            node_name: metadata.name.clone(),
            stage: EditorSaveFailureStage::SchemaValidation,
            message: issues
                .iter()
                .map(|issue| {
                    items::validation_message(issue, schema.as_ref().map(|s| s.definition))
                })
                .collect::<Vec<_>>()
                .join("; "),
        });
    }
    metadata.properties = serde_json::Value::Object(properties);

    graph
        .commit_edit(&edit, &CancellationToken::new())
        .map_err(|error| {
            use EditorSaveFailureStage::{Conflict, Persistence, SchemaValidation};
            let (stage, message) = match &error {
                EditError::NodeChanged(_)
                | EditError::EdgeChanged(_)
                | EditError::Deleted(_)
                | EditError::AlreadyExists(_) => (
                    Conflict,
                    format!("Copy your changes, then discard and reopen to reconcile: {error}"),
                ),
                EditError::OntologyChanged => (Conflict, error.to_string()),
                EditError::Database(_) | EditError::Storage(_) | EditError::Cancelled(_) => {
                    (Persistence, format!("Check storage and retry: {error:#}"))
                }
                EditError::MissingEndpoint(_) => (
                    SchemaValidation,
                    format!("Choose an existing endpoint or remove the row: {error}"),
                ),
                EditError::InvalidEdge { key, reason } => {
                    let row = rows
                        .iter()
                        .position(|row| row.key().as_ref() == Some(key))
                        .map(|i| format!(" on row {}", i + 1))
                        .unwrap_or_default();
                    (
                        SchemaValidation,
                        format!(
                            "Invalid relationship{row} ({}): {reason:#}. Check type and endpoints.",
                            key.edge_type.as_str()
                        ),
                    )
                }
                _ => (
                    SchemaValidation,
                    format!("Correct the draft and retry: {error:#}"),
                ),
            };
            EditorSaveFailure {
                node_id: edit.node.id,
                node_name: edit.node.name.clone(),
                stage,
                message,
            }
        })
}

impl Focusable for NodeEditorPanel {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

fn relative_tab_index(active: usize, len: usize, previous: bool) -> Option<usize> {
    if len == 0 || active >= len {
        return None;
    }
    Some(if previous {
        active.checked_sub(1).unwrap_or(len - 1)
    } else {
        (active + 1) % len
    })
}

fn remap_index_after_move(index: usize, from: usize, to: usize) -> usize {
    if index == from {
        to
    } else if from < index && index <= to {
        index - 1
    } else if to <= index && index < from {
        index + 1
    } else {
        index
    }
}

#[cfg(test)]
mod tests {
    use super::{
        EditorSaveFailure, EditorSaveFailureStage, EditorSaveResult, persist_editor_values,
        relative_tab_index, remap_index_after_move,
    };
    use std::collections::HashMap;
    use tempfile::TempDir;
    use u_forge_core::{
        KnowledgeGraph, ObjectMetadata, ObjectTypeSchema, PropertySchema, SchemaDefinition,
    };

    fn graph_with_spell_schema() -> (KnowledgeGraph, TempDir) {
        let temp = TempDir::new().unwrap();
        let graph = KnowledgeGraph::new(temp.path()).unwrap();
        let mut schema = SchemaDefinition::new(
            "imported_schemas".to_string(),
            "1.0.0".to_string(),
            "test".to_string(),
        );
        schema.add_object_type(
            "spell".to_string(),
            ObjectTypeSchema::new("spell".to_string(), "Spell".to_string())
                .with_property("level".to_string(), PropertySchema::number("level"))
                .with_required_property("level".to_string()),
        );
        graph.get_schema_manager().save_schema(&schema).unwrap();
        (graph, temp)
    }

    #[test]
    fn relative_tab_navigation_wraps_and_rejects_stale_state() {
        assert_eq!(relative_tab_index(0, 3, false), Some(1));
        assert_eq!(relative_tab_index(2, 3, false), Some(0));
        assert_eq!(relative_tab_index(0, 3, true), Some(2));
        assert_eq!(relative_tab_index(2, 3, true), Some(1));
        assert_eq!(relative_tab_index(0, 0, false), None);
        assert_eq!(relative_tab_index(3, 3, false), None);
    }

    #[test]
    fn tab_reordering_preserves_the_active_item() {
        assert_eq!(remap_index_after_move(1, 1, 3), 3);
        assert_eq!(remap_index_after_move(2, 1, 3), 1);
        assert_eq!(remap_index_after_move(3, 1, 3), 2);
        assert_eq!(remap_index_after_move(3, 3, 0), 0);
        assert_eq!(remap_index_after_move(0, 3, 0), 1);
        assert_eq!(remap_index_after_move(1, 3, 0), 2);
        assert_eq!(remap_index_after_move(4, 1, 3), 4);
    }

    #[test]
    fn currency_details_rejects_a_numeric_quantity_without_writing() {
        let temp = tempfile::tempdir().unwrap();
        let graph = KnowledgeGraph::new(temp.path()).unwrap();
        let schema = super::quantity::schema();
        graph.get_schema_manager().save_schema(&schema).unwrap();
        let original = ObjectMetadata::new("currency".into(), "Crowns".into())
            .with_schema("imported_schemas".into())
            .with_json_property("quantity".into(), serde_json::json!("1"));
        graph.add_object(original.clone()).unwrap();
        let mut tab = super::EditorTab::from_edit(graph.begin_patch(original.id).unwrap());
        tab.edited_values
            .insert("quantity".into(), serde_json::json!(42));
        let error =
            persist_editor_values(&graph, &tab.baseline, &tab.edited_values, &[]).unwrap_err();
        assert_eq!(error.stage, EditorSaveFailureStage::SchemaValidation);
        assert_eq!(
            graph.get_object(tab.node_id).unwrap().unwrap().properties,
            original.properties
        );
    }

    #[test]
    fn editor_save_normalizes_before_the_final_write() {
        let (graph, _temp) = graph_with_spell_schema();
        let original = ObjectMetadata::new("spell".to_string(), "Shield".to_string());
        let edited = HashMap::from([
            (
                "name".to_string(),
                serde_json::Value::String("Shield".to_string()),
            ),
            (
                "level".to_string(),
                serde_json::Value::String("3".to_string()),
            ),
        ]);

        let persisted =
            persist_editor_values(&graph, &graph.begin_create(original.clone()), &edited, &[])
                .unwrap();

        assert_eq!(
            persisted.committed.node().get_json_property("level"),
            Some(&serde_json::json!(3.0))
        );
        assert!(graph.get_object(original.id).unwrap().is_some());
    }

    #[test]
    fn editor_save_returns_actionable_preflight_failure_without_writing() {
        let (graph, _temp) = graph_with_spell_schema();
        let original = ObjectMetadata::new("spell".to_string(), "Incomplete".to_string());
        let edited = HashMap::from([(
            "name".to_string(),
            serde_json::Value::String("Incomplete".to_string()),
        )]);

        let failure =
            persist_editor_values(&graph, &graph.begin_create(original.clone()), &edited, &[])
                .unwrap_err();

        assert_eq!(failure.stage, EditorSaveFailureStage::SchemaValidation);
        assert!(
            failure
                .message
                .contains("required property 'level' is missing")
        );
        assert!(graph.get_object(original.id).unwrap().is_none());
    }

    #[test]
    fn editor_bound_fields_and_preflight_follow_the_same_definition_as_save() {
        let (graph, _temp) = graph_with_spell_schema();
        let mut archive = SchemaDefinition::new("archive".into(), "1".into(), String::new());
        archive.add_object_type(
            "spell".into(),
            ObjectTypeSchema::new("spell".into(), String::new())
                .with_property("duration".into(), PropertySchema::number("duration"))
                .with_required_property("duration".into()),
        );
        graph.get_schema_manager().save_schema(&archive).unwrap();
        let draft = super::EditorTab::from_edit(
            graph.begin_create(ObjectMetadata::new("spell".into(), "New".into())),
        );
        assert!(
            draft
                .field_specs()
                .iter()
                .any(|s| s.key == "level" && s.required)
        );
        let original = ObjectMetadata::new("spell".into(), "Old".into())
            .with_schema("archive".into())
            .with_json_property("duration".into(), serde_json::json!(1));
        graph.add_object(original.clone()).unwrap();
        let mut tab = super::EditorTab::from_edit(graph.begin_patch(original.id).unwrap());
        let fields = tab.field_specs();
        assert!(fields.iter().any(|s| s.key == "duration"
            && s.required
            && matches!(s.field_kind, u_forge_core::PropertyType::Number)));
        assert!(
            !fields
                .iter()
                .any(|s| matches!(s.key.as_str(), "level" | "tags" | "description"))
        );
        tab.edited_values
            .insert("duration".into(), serde_json::json!("8"));
        persist_editor_values(&graph, &tab.baseline, &tab.edited_values, &[]).unwrap();
        let stored = graph.get_object(tab.node_id).unwrap().unwrap();
        assert_eq!(stored.schema_name.as_deref(), Some("archive"));
        assert_eq!(stored.properties, serde_json::json!({"duration":8.0}));
    }

    #[test]
    fn editor_save_rejects_misrouted_binding_before_writing() {
        let (graph, _temp) = graph_with_spell_schema();
        graph
            .get_schema_manager()
            .save_schema(&SchemaDefinition::create_default())
            .unwrap();
        let original = ObjectMetadata::new("spell".to_string(), "Misrouted".to_string())
            .with_schema("default".to_string());
        let edited = HashMap::from([
            (
                "name".to_string(),
                serde_json::Value::String("Misrouted".to_string()),
            ),
            ("level".to_string(), serde_json::json!(3)),
        ]);

        let failure =
            persist_editor_values(&graph, &graph.begin_create(original.clone()), &edited, &[])
                .unwrap_err();

        assert_eq!(failure.stage, EditorSaveFailureStage::SchemaValidation);
        assert!(failure.message.contains("unknown object type 'spell'"));
        assert!(graph.get_object(original.id).unwrap().is_none());
    }

    #[test]
    fn editor_save_returns_final_persistence_failure_without_writing() {
        let (graph, temp) = graph_with_spell_schema();
        rusqlite::Connection::open(temp.path().join("knowledge.db")).unwrap()
            .execute_batch("CREATE TRIGGER reject_insert BEFORE INSERT ON nodes BEGIN SELECT RAISE(ABORT, 'rejected by fixture'); END;").unwrap();
        let original = ObjectMetadata::new("spell".into(), "Valid".into());
        let edited = HashMap::from([("level".into(), serde_json::json!(3))]);
        let failure =
            persist_editor_values(&graph, &graph.begin_create(original.clone()), &edited, &[])
                .unwrap_err();
        assert_eq!(failure.stage, EditorSaveFailureStage::Persistence);
        assert!(
            failure.message.contains("rejected by fixture"),
            "{}",
            failure.message
        );
        assert!(graph.get_object(original.id).unwrap().is_none());
    }

    #[test]
    fn save_failure_summary_identifies_each_unsaved_node_and_cause() {
        let first_id = u_forge_core::ObjectId::new_v4();
        let second_id = u_forge_core::ObjectId::new_v4();
        let result = EditorSaveResult {
            failures: vec![
                EditorSaveFailure {
                    node_id: first_id,
                    node_name: "First".to_string(),
                    stage: EditorSaveFailureStage::SchemaValidation,
                    message: "required property 'role' is missing".to_string(),
                },
                EditorSaveFailure {
                    node_id: second_id,
                    node_name: "Second".to_string(),
                    stage: EditorSaveFailureStage::Persistence,
                    message: "database is read-only".to_string(),
                },
            ],
            ..EditorSaveResult::default()
        };

        let message = result.user_diagnostic().unwrap();
        assert_eq!(message.lines().next(), Some("2 unsaved"));
        for detail in [
            "First",
            "required property 'role' is missing",
            "Second",
            "database is read-only",
        ] {
            assert!(message.contains(detail), "{message}");
        }
    }
}
