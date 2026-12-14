#[cfg(test)]
mod dirty_tests;
pub(crate) mod field_spec;
mod relationships;
mod render;

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    Context, Entity, FocusHandle, Focusable, Pixels, Point, ScrollHandle, Subscription, prelude::*,
};
use parking_lot::RwLock;
use u_forge_core::{
    Edge, EdgeEdit, EditError, EditReceipt, GraphEdit, KnowledgeGraph, ObjectId, ObjectMetadata,
    PropertyType, queue::CancellationToken,
};
use u_forge_graph_view::GraphSnapshot;

use crate::editable::{TextArrowKey, TextChanged, TextFieldView, TextSubmit};
use crate::selection_model::SelectionModel;

pub(crate) use field_spec::{EditableEdge, EditorTab};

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
        let display_name = if self.node_name.trim().is_empty() {
            format!("unnamed node {}", self.node_id)
        } else {
            format!("\"{}\"", self.node_name)
        };
        format!(
            "Could not save {display_name} during {}: {}",
            self.stage.label(),
            self.message
        )
    }
}

#[derive(Debug, Default)]
pub(crate) struct EditorSaveResult {
    pub(crate) saved_ids: Vec<ObjectId>,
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
        if self.saved_ids.is_empty() && !self.has_failures() {
            return None;
        }
        let mut summary = format!(
            "{} saved · {} unsaved",
            self.saved_ids.len(),
            self.failures.len()
        );
        for failure in &self.failures {
            summary.push_str(" · ");
            summary.push_str(&failure.user_message());
        }
        Some(summary)
    }
}

// ── Edge node-selector dropdown state ─────────────────────────────────────────

/// Tracks the state of a filterable node-selector dropdown used when editing
/// the `from` or `to` endpoint of an edge row.
pub(crate) struct EdgeNodeDropdown {
    /// Index into the active tab's `edited_edges` vec.
    pub(crate) edge_idx: usize,
    /// `false` = editing the "from" endpoint, `true` = editing the "to" endpoint.
    pub(crate) is_target: bool,
    /// The text field entity used to filter the node list.
    pub(crate) filter_entity: Entity<TextFieldView>,
    /// Current filter text (kept in sync via `TextChanged` subscription).
    pub(crate) filter_text: String,
    /// Subscription that keeps the `TextChanged` handler alive.
    pub(crate) _filter_sub: Subscription,
    /// Subscription that selects the highlighted result when Enter is pressed.
    pub(crate) _submit_sub: Subscription,
    /// Subscription that moves the highlight on Up/Down arrow keys.
    pub(crate) _arrow_sub: Subscription,
    /// Index of the currently highlighted candidate (0 = first).
    pub(crate) highlighted_idx: usize,
}

#[derive(Clone)]
struct TabContextMenuState {
    position: Point<Pixels>,
    index: usize,
    focus: FocusHandle,
}

// ── Node editor panel ─────────────────────────────────────────────────────────

/// Editor panel with browser-style tabs for editing nodes.
///
/// Observes `SelectionModel` and opens tabs as nodes are selected.
pub(crate) struct NodeEditorPanel {
    pub(crate) focus: FocusHandle,
    pub(crate) tabs: Vec<EditorTab>,
    pub(crate) active_tab: Option<usize>,
    /// Keeps the active tab visible when tabs are opened, selected, or moved.
    tab_bar_scroll: ScrollHandle,
    /// Right-click actions for a Details tab.
    tab_context_menu: Option<TabContextMenuState>,
    #[allow(dead_code)]
    selection: Entity<SelectionModel>,
    #[allow(dead_code)]
    pub(crate) snapshot: Arc<RwLock<GraphSnapshot>>,
    pub(crate) graph: Arc<KnowledgeGraph>,
    /// Open dropdown field key (for enum fields).
    pub(crate) dropdown_open: Option<String>,
    /// Measured panel size in pixels, updated each frame via canvas measurement.
    pub(crate) panel_size: gpui::Size<Pixels>,
    /// Subscriptions to text field changes — kept alive so events fire.
    _field_subs: Vec<Subscription>,
    _selection_sub: Subscription,
    /// Active inline-add text field for array fields: (field_key, entity, subscription).
    pub(crate) array_add_field: Option<(String, Entity<TextFieldView>, Subscription)>,

    // ── Edge editing state ────────────────────────────────────────────────
    /// Active node-selector dropdown for edge from/to fields.
    pub(crate) edge_node_dropdown: Option<EdgeNodeDropdown>,
    /// Subscriptions to edge-type text field changes (per active tab).
    _edge_type_subs: Vec<Subscription>,
}

impl NodeEditorPanel {
    pub(crate) fn new(
        snapshot: Arc<RwLock<GraphSnapshot>>,
        selection: Entity<SelectionModel>,
        graph: Arc<KnowledgeGraph>,
        cx: &mut Context<Self>,
    ) -> Self {
        let sub = cx.observe(&selection, |this: &mut Self, sel, cx| {
            let selected_id = sel.read(cx).selected_node_id;
            if let Some(node_id) = selected_id {
                this.array_add_field = None;
                this.edge_node_dropdown = None;
                this.open_or_focus_tab(node_id, cx);
            }
            cx.notify();
        });
        Self {
            focus: cx.focus_handle(),
            tabs: Vec::new(),
            active_tab: None,
            tab_bar_scroll: ScrollHandle::new(),
            tab_context_menu: None,
            selection,
            snapshot,
            graph,
            dropdown_open: None,
            panel_size: gpui::Size {
                width: gpui::px(900.0),
                height: gpui::px(400.0),
            },
            _field_subs: Vec::new(),
            _selection_sub: sub,
            array_add_field: None,
            edge_node_dropdown: None,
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
            Ok(edit) => self.open_edit(edit, cx),
            Err(error) => tracing::warn!(%node_id, %error, "Cannot open Details"),
        }
    }

    pub(crate) fn open_new_draft(&mut self, meta: ObjectMetadata, cx: &mut Context<Self>) {
        self.open_edit(self.graph.begin_create(meta), cx);
    }

    fn make_tab(
        edit: GraphEdit,
        name_map: &HashMap<ObjectId, String>,
        cx: &mut Context<Self>,
    ) -> EditorTab {
        let mut new_tab = EditorTab::from_edit(edit);
        let mut db_edges: Vec<_> = new_tab
            .baseline
            .original()
            .into_iter()
            .flat_map(|snapshot| snapshot.edges().values())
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
        let field_entities = &mut new_tab.field_entities;
        for spec in &specs {
            match &spec.field_kind {
                PropertyType::Text
                | PropertyType::String
                | PropertyType::Number
                | PropertyType::Reference(_)
                | PropertyType::Object(_) => {
                    let multiline = spec.multiline;
                    let placeholder = spec.label.clone();
                    let key = spec.key.clone();
                    let entity = cx.new(|cx| {
                        let mut tf = TextFieldView::new(multiline, &placeholder, cx);
                        let val_str: String = edited_values
                            .get(&key)
                            .map(|v| match v {
                                serde_json::Value::String(s) => s.clone(),
                                other => other.to_string(),
                            })
                            .unwrap_or_default();
                        tf.set_content(&val_str, cx);
                        tf
                    });
                    field_entities.insert(spec.key.clone(), entity);
                }
                PropertyType::Enum(_) => {
                    let key = spec.key.clone();
                    let entity = cx.new(|cx| {
                        let mut tf = TextFieldView::new(false, &spec.label, cx);
                        let val = edited_values
                            .get(&key)
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        tf.set_content(val, cx);
                        tf
                    });
                    field_entities.insert(spec.key.clone(), entity);
                }
                _ => {}
            }
        }

        new_tab.edited_edges = edited_edges;
        new_tab.edge_type_entities = edge_type_entities;

        new_tab
    }

    fn open_edit(&mut self, edit: GraphEdit, cx: &mut Context<Self>) {
        self.tab_context_menu = None;
        let new_tab = Self::make_tab(edit, &self.build_node_name_map(), cx);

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
        self.tab_context_menu = None;
        self.edge_node_dropdown = None;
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
        self.edge_node_dropdown = None;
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
        self.edge_node_dropdown = None;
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
    pub(crate) fn refresh_clean_edges(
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
            if tab
                .baseline
                .original()
                .is_some_and(|old| old.edges() == current.edges())
            {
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
            self.edge_node_dropdown = None;
            self.rebuild_field_subscriptions(cx);
        }
    }

    /// A cascade can refresh clean previews, but never rebase a dirty draft.
    pub(crate) fn remove_stale_edge_refs(&mut self, deleted_id: ObjectId, cx: &mut Context<Self>) {
        let names = self.build_node_name_map();
        for tab in &mut self.tabs {
            if !tab.dirty
                && tab
                    .edited_edges
                    .iter()
                    .any(|e| e.from == Some(deleted_id) || e.to == Some(deleted_id))
                && let Ok(edit) = self.graph.begin_patch(tab.node_id)
            {
                tab.refresh(edit, &names, cx);
            }
        }
        self.edge_node_dropdown = None;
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
                    if self.active_tab == Some(index) {
                        self.edge_node_dropdown = None;
                    }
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
            .iter()
            .filter(|tab| !tab.dirty && affected.contains(&tab.node_id))
            .filter_map(|tab| {
                self.graph
                    .begin_patch(tab.node_id)
                    .ok()
                    .map(|edit| (tab.node_id, edit))
            })
            .collect();
        self.refresh_clean_edges(patches, cx);
        cx.notify();
        self.rebuild_field_subscriptions(cx);
        result
    }

    pub(crate) fn has_dirty_tabs(&self) -> bool {
        self.tabs.iter().any(|t| t.dirty)
    }

    // ── Array inline add ──────────────────────────────────────────────────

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
                    .entry(key)
                    .or_insert_with(|| serde_json::Value::Array(Vec::new()));
                if let Some(a) = arr.as_array_mut() {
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
        // Close any open dropdown that references this or later indices.
        self.edge_node_dropdown = None;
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

    /// Open the filterable node-selector dropdown for an edge endpoint.
    pub(crate) fn open_edge_dropdown(
        &mut self,
        edge_idx: usize,
        is_target: bool,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        // Close any existing dropdown first.
        self.edge_node_dropdown = None;
        self.dropdown_open = None;

        let filter_entity = cx.new(|cx| {
            let mut field = TextFieldView::new(false, "search nodes\u{2026}", cx);
            field.picker = true;
            field
        });
        // Do not let the panel take the new filter’s focus on mouse-down.
        window.prevent_default();
        filter_entity.read(cx).focus_handle(cx).focus(window, cx);

        let sub = cx.subscribe(&filter_entity, {
            move |this: &mut Self, _tf, event: &TextChanged, cx| {
                if let Some(dd) = &mut this.edge_node_dropdown {
                    dd.filter_text = event.0.clone();
                    dd.highlighted_idx = 0; // Reset to first result when filter changes.
                }
                cx.notify();
            }
        });

        let submit_sub = cx.subscribe(&filter_entity, {
            move |this: &mut Self, _tf, _event: &TextSubmit, cx| {
                let (filter_lower, highlighted) = match &this.edge_node_dropdown {
                    Some(dd) => (dd.filter_text.to_lowercase(), dd.highlighted_idx),
                    None => return,
                };
                let candidates = this.edge_candidates(&filter_lower);
                let target = highlighted.min(candidates.len().saturating_sub(1));
                if let Some((id, name, _)) = candidates.into_iter().nth(target) {
                    this.select_edge_node(id, name, cx);
                }
            }
        });

        let arrow_sub = cx.subscribe(&filter_entity, {
            move |this: &mut Self, _tf, event: &TextArrowKey, cx| {
                let filter_lower = match &this.edge_node_dropdown {
                    Some(dd) => dd.filter_text.to_lowercase(),
                    None => return,
                };
                let count = this.edge_candidates(&filter_lower).len();
                if let Some(dd) = &mut this.edge_node_dropdown {
                    if event.0 {
                        // Down
                        dd.highlighted_idx = (dd.highlighted_idx + 1).min(count.saturating_sub(1));
                    } else {
                        // Up
                        dd.highlighted_idx = dd.highlighted_idx.saturating_sub(1);
                    }
                }
                cx.notify();
            }
        });

        self.edge_node_dropdown = Some(EdgeNodeDropdown {
            edge_idx,
            is_target,
            filter_entity,
            filter_text: String::new(),
            _filter_sub: sub,
            _submit_sub: submit_sub,
            _arrow_sub: arrow_sub,
            highlighted_idx: 0,
        });
        cx.notify();
    }

    /// Select a node in the currently-open edge dropdown and close it.
    pub(crate) fn select_edge_node(
        &mut self,
        node_id: ObjectId,
        node_name: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(dd) = self.edge_node_dropdown.take()
            && let Some(tab_idx) = self.active_tab
            && let Some(tab) = self.tabs.get_mut(tab_idx)
            && let Some(edge) = tab.edited_edges.get_mut(dd.edge_idx)
        {
            if dd.is_target {
                edge.to = Some(node_id);
                edge.to_name = node_name;
            } else {
                edge.from = Some(node_id);
                edge.from_name = node_name;
            }
            tab.recompute_dirty();
        }
        cx.notify();
    }

    // ── Subscription management ───────────────────────────────────────────

    /// Rebuild property-field text change subscriptions for the active tab.
    fn rebuild_field_subscriptions(&mut self, cx: &mut Context<Self>) {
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
        let mut fresh = NodeEditorPanel::make_tab(edit, names, cx);
        fresh.pinned = self.pinned;
        fresh.active_subtab = self.active_subtab;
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
        if !seen.insert(key.clone()) {
            problems.push(format!(
                "Relationship {number}: change or remove the duplicate row"
            ));
        } else if key.from != metadata.id && key.to != metadata.id {
            problems.push(format!(
                "Relationship {number}: select this item as source or target"
            ));
        } else if row.original_key.as_ref() != Some(&key) {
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
                .filter(|key| !seen.contains(*key))
                .cloned()
                .map(EdgeEdit::Remove),
        );
    }

    // Preserve authored properties not represented by a control.
    let mut properties = metadata.properties.as_object().cloned().unwrap_or_default();
    for (key, value) in edited_values {
        if key == "name" {
            continue;
        }
        if key == "description" && value.as_str().is_some_and(str::is_empty) {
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
                .map(ToString::to_string)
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
    fn currency_details_save_preserves_string_quantity_without_synthetic_tags() {
        let temp = tempfile::tempdir().unwrap();
        let graph = KnowledgeGraph::new(temp.path()).unwrap();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../defaults/schemas/Sine Nomine");
        let schema = u_forge_core::SchemaIngestion::load_schemas_from_directory(
            path,
            "imported_schemas",
            "1",
        )
        .unwrap();
        graph.get_schema_manager().save_schema(&schema).unwrap();
        let original = ObjectMetadata::new("currency".into(), "Crowns".into())
            .with_schema("imported_schemas".into())
            .with_json_property("quantity".into(), serde_json::json!("1"));
        graph.add_object(original.clone()).unwrap();
        let mut tab = super::EditorTab::from_edit(graph.begin_patch(original.id).unwrap());
        assert!(!tab.edited_values.contains_key("tags"));
        tab.edited_values
            .insert("quantity".into(), serde_json::json!("42"));
        persist_editor_values(&graph, &tab.baseline, &tab.edited_values, &[]).unwrap();
        let stored = graph.get_object(tab.node_id).unwrap().unwrap();
        assert_eq!(stored.properties, serde_json::json!({"quantity":"42"}));
        tab.edited_values
            .insert("quantity".into(), serde_json::json!(42));
        let error =
            persist_editor_values(&graph, &tab.baseline, &tab.edited_values, &[]).unwrap_err();
        assert!(
            error
                .message
                .contains("property 'quantity': expected string, got number")
        );
        assert_eq!(
            graph.get_object(tab.node_id).unwrap().unwrap().properties,
            stored.properties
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
    fn editor_save_failure_summary_is_stable() {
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

        assert_eq!(
            result.user_diagnostic().as_deref(),
            Some(
                "0 saved · 2 unsaved · Could not save \"First\" during schema validation: required property 'role' is missing · Could not save \"Second\" during persistence: database is read-only"
            )
        );
    }
}
