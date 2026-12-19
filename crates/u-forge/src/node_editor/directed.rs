//! A focused sub-form of a Details tab. Only Stage changes GraphEdit.edges;
//! only the existing tab save path commits that edit.
use super::*;
use gpui::{
    Window,
    component::{Sizable, button::Button},
};
use u_forge_core::{EdgeAnchor, EdgeKey, EdgeType, schema::Outgoing};
mod picker;
mod summary;
mod view;
use picker::{Choice, Picker};
pub(super) use summary::{Names, distinguish};

pub(super) fn exact(edit: &GraphEdit, label: &str) -> bool {
    edit.ontology()
        .edge(label)
        .is_some_and(|s| s.definition.rule.is_some())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Route {
    incoming: bool,
    label: String,
    peer_type: String,
    local: Option<String>,
    remote: Option<String>,
}

#[derive(Default)]
pub(super) struct Browser {
    pub(super) scroll: gpui::ScrollHandle,
    add: Option<Picker<Route>>,
    pub(super) filter: Option<(Entity<TextFieldView>, Subscription)>,
}

impl EditorTab {
    fn routes(&self) -> Vec<Route> {
        let ontology = self.baseline.ontology();
        let mut choices = Vec::new();
        for label in ontology.edge_names() {
            let Some(rule) = ontology
                .edge(label)
                .filter(|s| {
                    ontology
                        .object(&self.object_type, self.baseline.node.schema_name.as_deref())
                        .is_some_and(|o| o.schema.name == s.schema.name)
                })
                .and_then(|s| s.definition.rule.as_ref())
            else {
                continue;
            };
            for (source, endpoints) in &rule.endpoints {
                for e in endpoints {
                    if source == &self.object_type {
                        choices.push(Route {
                            incoming: false,
                            label: label.into(),
                            peer_type: e.target_type.clone(),
                            local: e.source_collection.clone(),
                            remote: e.target_collection.clone(),
                        });
                    }
                    if e.target_type == self.object_type {
                        choices.push(Route {
                            incoming: true,
                            label: label.into(),
                            peer_type: source.clone(),
                            local: e.target_collection.clone(),
                            remote: e.source_collection.clone(),
                        });
                    }
                }
            }
        }
        choices.sort_by_cached_key(|r| (r.incoming, r.caption(self), r.peer_type.clone()));
        choices
    }

    fn owns_key(&self, key: &EdgeKey) -> bool {
        self.relationship
            .as_ref()
            .and_then(|form| form.original.as_ref())
            .is_some_and(|edge| EdgeKey::from(edge) == *key)
            || self
                .baseline
                .edges
                .iter()
                .any(|op| operation_key(op) == *key)
    }

    fn committed_edges(&self) -> Option<&HashMap<EdgeKey, Edge>> {
        self.peer_edges
            .as_ref()
            .or_else(|| self.baseline.original().map(|s| s.edges()))
    }

    /// Undo against what the user saw, so unlinking a peer's new edge isn't
    /// mistaken for cancelling a staged addition. Save still checks the original.
    fn stage_key(&mut self, key: EdgeKey, value: Option<Edge>) {
        self.baseline.edges.retain(|op| operation_key(op) != key);
        if self.committed_edges().and_then(|edges| edges.get(&key)) != value.as_ref() {
            self.baseline
                .edges
                .push(value.map_or(EdgeEdit::Remove(key), EdgeEdit::Put));
        }
    }
}

fn operation_key(op: &EdgeEdit) -> EdgeKey {
    match op {
        EdgeEdit::Put(e) => e.into(),
        EdgeEdit::Remove(k) => k.clone(),
    }
}

impl Route {
    fn display_label(&self, tab: &EditorTab) -> String {
        let rule = tab
            .baseline
            .ontology()
            .edge(&self.label)
            .unwrap()
            .definition
            .rule
            .as_ref()
            .unwrap();
        if self.incoming {
            match &rule.inverse_label {
                Some(label) => label.replace('_', " "),
                None => format!("Incoming: {}", self.label.replace('_', " ")),
            }
        } else {
            self.label.replace('_', " ")
        }
    }

    fn choice(&self, tab: &EditorTab) -> Choice<Self> {
        let direction = if self.incoming {
            "Incoming"
        } else {
            "Outgoing"
        };
        Choice {
            value: self.clone(),
            title: format!(
                "{} {} · {}",
                if self.incoming { "←" } else { "→" },
                self.peer_type,
                self.caption(tab)
            ),
            search: format!(
                "{direction} {} {}",
                self.label,
                self.label.replace('_', " ")
            ),
        }
    }

    fn caption(&self, tab: &EditorTab) -> String {
        let mut caption = self.display_label(tab);
        if let Some(name) = &self.local {
            caption.push_str(&format!(" · this {}: {name}", tab.object_type))
        }
        if let Some(name) = &self.remote {
            caption.push_str(&format!(" · other {}: {name}", self.peer_type))
        }
        caption
    }

    fn matches(&self, owner: ObjectId, edge: &Edge) -> bool {
        let (id, local, remote) = if self.incoming {
            (edge.to, &edge.to_anchor, &edge.from_anchor)
        } else {
            (edge.from, &edge.from_anchor, &edge.to_anchor)
        };
        owner == id
            && self.label == edge.edge_type.as_str()
            && self.local.as_ref() == local.as_ref().map(|a| &a.collection)
            && self.remote.as_ref() == remote.as_ref().map(|a| &a.collection)
    }
}

struct Field {
    name: String,
    required: bool,
    input: Input,
}

enum Input {
    Prose(Entity<TextFieldView>),
    Choice(Vec<String>, String),
}

pub(super) struct Form {
    route: Route,
    original: Option<Edge>,
    peer: Option<ObjectMetadata>,
    local: Option<Box<EdgeAnchor>>,
    remote: Option<Box<EdgeAnchor>>,
    fields: Vec<Field>,
    owners: Option<Picker<ObjectId>>,
    endpoints: Option<Picker<Route>>,
    local_items: Option<Picker<EdgeAnchor>>,
    remote_items: Option<Picker<EdgeAnchor>>,
    error: Option<String>,
    review: Option<Edge>,
    focus: FocusHandle,
    scroll: gpui::ScrollHandle,
    // GraphSnapshot intentionally lacks explicit schema bindings. Only
    // ambiguous object types need a saved namespace lookup at open time.
    eligible: Option<std::collections::HashSet<ObjectId>>,
}

impl Form {
    fn open(
        tab: &EditorTab,
        route: Route,
        original: Option<Edge>,
        peer: Option<ObjectMetadata>,
        graph: &KnowledgeGraph,
        cx: &mut Context<NodeEditorPanel>,
    ) -> Self {
        let ontology = tab.baseline.ontology();
        let selected = ontology.edge(&route.label).unwrap();
        let def = selected.definition;
        let mut error = None;
        let eligible = tab
            .routes()
            .iter()
            .any(|r| r.label == route.label && ontology.object_variants(&r.peer_type).len() > 1)
            .then(|| {
                graph
                    .get_all_objects()
                    .unwrap_or_else(|e| {
                        error = Some(format!("Cannot load saved schema bindings: {e}"));
                        Vec::new()
                    })
                    .into_iter()
                    .filter(|node| {
                        ontology
                            .object(&node.object_type, node.schema_name.as_deref())
                            .is_some_and(|o| o.schema.name == selected.schema.name)
                    })
                    .map(|node| node.id)
                    .collect()
            });
        let mut fields = Vec::new();
        for (name, property) in &def.properties {
            let value = original
                .as_ref()
                .and_then(|e| e.metadata.get(name))
                .cloned()
                .unwrap_or_default();
            let input = match &property.property_type {
                PropertyType::Enum(options) => Input::Choice(options.clone(), value),
                kind => Input::Prose(cx.new(|cx| {
                    let mut input = TextFieldView::new(
                        *kind == PropertyType::Text || value.contains('\n'),
                        name,
                        cx,
                    );
                    input.set_content(&value, cx);
                    input
                })),
            };
            fields.push(Field {
                name: name.clone(),
                required: property.validation.as_ref().is_some_and(|v| v.required),
                input,
            });
        }
        fields.sort_by_key(|f| (!f.required, f.name.clone()));
        let (local, remote) = original
            .as_ref()
            .map(|e| {
                if route.incoming {
                    (e.to_anchor.clone(), e.from_anchor.clone())
                } else {
                    (e.from_anchor.clone(), e.to_anchor.clone())
                }
            })
            .unwrap_or_default();
        Self {
            route,
            original,
            peer,
            local,
            remote,
            fields,
            owners: None,
            endpoints: None,
            local_items: None,
            remote_items: None,
            error,
            review: None,
            focus: cx.focus_handle(),
            scroll: gpui::ScrollHandle::new(),
            eligible,
        }
    }

    // Reordering or editing a sibling is not a change to the chosen fact.
    fn same_endpoint(
        &self,
        tab: &EditorTab,
        before: &ObjectMetadata,
        after: &ObjectMetadata,
    ) -> bool {
        if before.object_type != after.object_type
            || before.schema_name != after.schema_name
            || before.name != after.name
        {
            return false;
        }
        let Some(anchor) = &self.remote else {
            return true;
        };
        let ontology = tab.baseline.ontology();
        matches!((ontology.anchor_item(before,anchor),ontology.anchor_item(after,anchor)),(Ok(a),Ok(b)) if a==b)
    }

    fn candidate(&self, tab: &EditorTab, cx: &gpui::App) -> Result<Edge, String> {
        let peer = self.peer.as_ref().ok_or_else(|| {
            format!(
                "Select a value for {} ({}).",
                if self.route.incoming { "From" } else { "To" },
                self.route.peer_type
            )
        })?;
        let ontology = tab.baseline.ontology();
        let namespace = &ontology.edge(&self.route.label).unwrap().schema.name;
        if peer.object_type != self.route.peer_type
            || ontology
                .object(&peer.object_type, peer.schema_name.as_deref())
                .is_none_or(|o| &o.schema.name != namespace)
        {
            return Err("This owner changed type or schema. Choose a compatible owner.".into());
        }
        let (from, to, source, target) = if self.route.incoming {
            (peer.id, tab.node_id, &self.remote, &self.local)
        } else {
            (tab.node_id, peer.id, &self.local, &self.remote)
        };
        let mut edge = self
            .original
            .clone()
            .unwrap_or_else(|| Edge::new(from, to, EdgeType::new(&self.route.label)));
        edge.from = from;
        edge.to = to;
        edge.from_anchor = source.clone();
        edge.to_anchor = target.clone();
        let changed = self
            .original
            .as_ref()
            .is_none_or(|old| EdgeKey::from(old) != EdgeKey::from(&edge));
        for local in [true, false] {
            let (collection, selected) = if local {
                (&self.route.local, &self.local)
            } else {
                (&self.route.remote, &self.remote)
            };
            let Some(collection) = collection else {
                continue;
            };
            let Some(item) = selected else {
                return Err(format!("Choose an item in {collection}"));
            };
            if !self
                .facts(tab, local)
                .iter()
                .any(|f| f.anchor == **item && (!changed || !f.retired))
            {
                return Err(format!("Missing or retired item in {collection}"));
            }
        }
        for field in &self.fields {
            let value = match &field.input {
                Input::Prose(e) => e.read(cx).value(cx).to_string(),
                Input::Choice(_, v) => v.clone(),
            };
            if field.required && value.trim().is_empty() {
                return Err(format!("{} is required", field.name));
            }
            if value.is_empty() {
                if edge
                    .metadata
                    .get(&field.name)
                    .is_some_and(|v| !v.is_empty())
                {
                    edge.metadata.remove(&field.name);
                }
            } else {
                edge.metadata.insert(field.name.clone(), value);
            }
        }
        Ok(edge)
    }
}

impl NodeEditorPanel {
    /// Show staged operations on both ends without copying them to a second
    /// tab's save set. The owner is the tab that first opened that key.
    pub(super) fn incident(&self, index: usize) -> HashMap<EdgeKey, Edge> {
        let tab = &self.tabs[index];
        let mut result = tab.committed_edges().cloned().unwrap_or_default();
        for op in self.tabs.iter().flat_map(|t| &t.baseline.edges) {
            match op {
                EdgeEdit::Remove(k) => {
                    result.remove(k);
                }
                EdgeEdit::Put(e) if e.from == tab.node_id || e.to == tab.node_id => {
                    result.insert(e.into(), e.clone());
                }
                _ => {}
            }
        }
        result
    }

    fn begin_relationship(
        &mut self,
        index: usize,
        route: Route,
        existing: Option<Edge>,
        (origin, trigger): (String, FocusHandle),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let requested = existing.as_ref().map(EdgeKey::from);
        let owner = requested
            .as_ref()
            .and_then(|key| self.tabs.iter().position(|tab| tab.owns_key(key)))
            .unwrap_or(index);
        if let Some(form) = &self.tabs[owner].relationship
            && (requested.is_none() || form.original.as_ref().map(EdgeKey::from) != requested)
        {
            let tab = &self.tabs[owner];
            self.tabs[index].relationship_notice = Some(format!(
                "Stage or cancel the open relationship in {} before opening this one.",
                tab.name
            ));
            cx.notify();
            return;
        }
        self.activate_tab(owner, cx);
        let tab = &mut self.tabs[owner];
        if let Some(form) = &tab.relationship {
            window.focus(&form.focus, cx);
            return;
        }
        let peer = existing.as_ref().and_then(|e| {
            let id = if e.from == tab.node_id { e.to } else { e.from };
            if id == tab.node_id {
                Some(tab.baseline.node.clone())
            } else {
                self.graph.get_object(id).ok().flatten()
            }
        });
        let route = if owner != index {
            let Some(route) = tab.routes().into_iter().find(|r| {
                r.matches(tab.node_id, existing.as_ref().unwrap())
                    && peer.as_ref().is_some_and(|p| p.object_type == r.peer_type)
            }) else {
                return;
            };
            route
        } else {
            route
        };
        let form = Form::open(tab, route, existing, peer, &self.graph, cx);
        window.focus(&form.focus, cx);
        tab.return_focus = (owner == index).then_some((origin, trigger));
        tab.relationship = Some(form);
        tab.recompute_dirty();
        cx.notify();
    }

    fn finish_relationship(
        &mut self,
        index: usize,
        action: Finish,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = &self.tabs[index];
        let Some(form) = tab.relationship.as_ref() else {
            return;
        };
        let old = form.original.as_ref().map(EdgeKey::from);
        let mut put = None;
        if matches!(action, Finish::Stage) {
            match self.checked_relationship(index, form, cx) {
                Err(message) => {
                    let form = self.tabs[index].relationship.as_mut().unwrap();
                    form.error = Some(message);
                    form.scroll.scroll_to_bottom();
                    cx.notify();
                    return;
                }
                Ok(edge)
                    if old.as_ref().is_some_and(|k| k != &EdgeKey::from(&edge))
                        && form.review.as_ref() != Some(&edge) =>
                {
                    let f = self.tabs[index].relationship.as_mut().unwrap();
                    f.error = None;
                    f.review = Some(edge);
                    f.scroll.scroll_to_bottom();
                    cx.notify();
                    return;
                }
                Ok(edge) => put = Some(edge),
            }
        }
        let tab = &mut self.tabs[index];
        if !matches!(action, Finish::Cancel) {
            if let Some(key) = old {
                tab.stage_key(key, None);
            }
            if let Some(edge) = put {
                tab.stage_key((&edge).into(), Some(edge));
            }
        }
        tab.relationship = None;
        tab.recompute_dirty();
        window.focus(
            tab.return_focus
                .as_ref()
                .map(|(_, h)| h)
                .unwrap_or(&self.focus),
            cx,
        );
        cx.notify();
    }

    fn checked_relationship(
        &self,
        index: usize,
        form: &Form,
        cx: &gpui::App,
    ) -> Result<Edge, String> {
        let tab = &self.tabs[index];
        let edge = form.candidate(tab, cx)?;
        let key = EdgeKey::from(&edge);
        let old = form.original.as_ref().map(EdgeKey::from);
        let one = tab
            .baseline
            .ontology()
            .edge(&form.route.label)
            .unwrap()
            .definition
            .rule
            .as_ref()
            .unwrap()
            .cardinality
            == Outgoing::One;
        let incident = self.incident(index);
        if old.as_ref() != Some(&key)
            && (incident.contains_key(&key)
                || (old.is_some()
                    && tab
                        .baseline
                        .original()
                        .is_some_and(|s| s.edges().contains_key(&key)))
                || self
                    .tabs
                    .iter()
                    .enumerate()
                    .any(|(i, t)| i != index && t.owns_key(&key)))
        {
            return Err(
                "That relationship already exists or is being edited. Open it instead.".into(),
            );
        }
        if one
            && incident.keys().any(|k| {
                k.from == edge.from
                    && k.from_anchor == edge.from_anchor
                    && k.edge_type == edge.edge_type
                    && Some(k) != old.as_ref()
            })
        {
            return Err("Only one target is allowed. Edit the existing relationship on its From tab to replace it.".into());
        }
        if let Some(peer) = &form.peer
            && peer.id != tab.node_id
        {
            let current = self.graph.get_object(peer.id).map_err(|e| e.to_string())?;
            if !current
                .as_ref()
                .is_some_and(|saved| form.same_endpoint(tab, peer, saved))
            {
                return Err(
                    "The other owner changed. Select it again to review its saved facts.".into(),
                );
            }
            if one
                && form.route.incoming
                && self
                    .graph
                    .get_relationships(peer.id)
                    .map_err(|e| e.to_string())?
                    .iter()
                    .any(|e| {
                        e.from == peer.id
                            && e.from_anchor == edge.from_anchor
                            && e.edge_type == edge.edge_type
                            && Some(EdgeKey::from(e)) != old
                    })
            {
                return Err(
                    "This source already has a target. Replace it from its From tab.".into(),
                );
            }
        }
        Ok(edge)
    }
}

#[derive(Clone, Copy)]
enum Finish {
    Cancel,
    Stage,
    Unlink,
}
