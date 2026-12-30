use std::collections::HashMap;

use gpui::Entity;
use u_forge_core::{Edge, EdgeKey, GraphEdit, ObjectId, PropertyType};

use crate::editable::TextFieldView;

// ── Constants ─────────────────────────────────────────────────────────────────

/// Target column width for the multi-column form layout.
pub(crate) const COLUMN_W: f32 = 300.0;

/// Non-control height of a single-line form field (label + gap).
const FIELD_CHROME_H: f32 = 24.0;

/// Baseline height of a multiline form field at the legacy 28 px control size.
const FIELD_H_MULTI_BASE: f32 = 104.0;

/// Which sub-tab is active inside a node editor tab.
#[derive(Clone, Copy, PartialEq, Default)]
pub(crate) enum SubTab {
    #[default]
    Properties,
    Edges,
}

// ── Field types ───────────────────────────────────────────────────────────────

/// Describes a single form field for rendering.
pub(crate) struct FieldSpec {
    pub(crate) key: String,
    pub(crate) label: String,
    pub(crate) required: bool,
    pub(crate) multiline: bool,
    pub(crate) field_kind: PropertyType,
}

impl FieldSpec {
    pub(crate) fn height(&self, control_height: f32) -> f32 {
        let single = FIELD_CHROME_H + control_height;
        let multiline = FIELD_H_MULTI_BASE + (control_height - 28.0).max(0.0);
        match &self.field_kind {
            PropertyType::Boolean => single,
            PropertyType::Array(_) => multiline,
            _ => {
                if self.multiline {
                    multiline
                } else {
                    single
                }
            }
        }
    }
}

/// Compare two JSON values for equality, treating string representations of
/// numbers/booleans as equal to their typed counterparts. This is needed because
/// the TextChanged handler always produces `Value::String`, but the original
/// properties may store `Value::Number` or `Value::Bool`.
pub(crate) fn values_equal(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    if a == b {
        return true;
    }
    // Compare by string representation: if both render to the same text, treat as equal.
    let a_str = match a {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let b_str = match b {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    a_str == b_str
}

// Missing properties can acquire blank text inputs or the empty tags array
// seeded by from_edit. Neither represents an edit; false and zero do.
pub(super) fn is_empty_control(key: &str, value: &serde_json::Value) -> bool {
    value.is_null()
        || value.as_str().is_some_and(str::is_empty)
        || (key == "tags" && value.as_array().is_some_and(Vec::is_empty))
}

// ── Edge editing types ────────────────────────────────────────────────────────

/// An edge being edited in the node editor.
///
/// Unlike the core `Edge` type this uses `Option<ObjectId>` for endpoints
/// because a freshly-added row starts with both endpoints unset until the user
/// picks nodes from the dropdowns.
pub(crate) struct EditableEdge {
    /// Identity in the tab's baseline, independent of row position or edited endpoints.
    pub(super) original_key: Option<EdgeKey>,
    /// Source node (left-hand side of the relationship).
    pub(crate) from: Option<ObjectId>,
    /// Target node (right-hand side of the relationship).
    pub(crate) to: Option<ObjectId>,
    /// The relationship label, e.g. `"led_by"`.
    pub(crate) edge_type: String,
    /// Cached display name of the `from` node (for rendering without a DB lookup).
    pub(crate) from_name: String,
    /// Cached display name of the `to` node (for rendering without a DB lookup).
    pub(crate) to_name: String,
}

impl EditableEdge {
    /// Create an `EditableEdge` from a persisted `Edge`, resolving display
    /// names from the provided lookup map.
    pub(crate) fn from_edge(edge: &Edge, names: &HashMap<ObjectId, String>) -> Self {
        Self {
            original_key: Some(edge.into()),
            from: Some(edge.from),
            to: Some(edge.to),
            edge_type: edge.edge_type.as_str().to_string(),
            from_name: names
                .get(&edge.from)
                .cloned()
                .unwrap_or_else(|| edge.from.to_string()),
            to_name: names
                .get(&edge.to)
                .cloned()
                .unwrap_or_else(|| edge.to.to_string()),
        }
    }

    /// Create a blank edge row (user will fill via dropdowns).
    pub(crate) fn empty() -> Self {
        Self {
            original_key: None,
            from: None,
            to: None,
            edge_type: String::new(),
            from_name: String::new(),
            to_name: String::new(),
        }
    }

    pub(super) fn key(&self) -> Option<EdgeKey> {
        // A stored label is an exact key. Only normalize newly authored text.
        let label = match &self.original_key {
            Some(key) if key.edge_type.as_str() == self.edge_type => self.edge_type.as_str(),
            _ => {
                let label = self.edge_type.trim();
                if label.is_empty() {
                    return None;
                }
                label
            }
        };
        Some(EdgeKey::plain(
            self.from?,
            self.to?,
            u_forge_core::EdgeType::new(label),
        ))
    }
}

// ── Editor tab ────────────────────────────────────────────────────────────────

/// A single editor tab representing one node being edited.
pub(crate) struct EditorTab {
    pub(crate) node_id: ObjectId,
    /// Workspace destination for this draft's first successful save only.
    pub(super) draft_group: Option<String>,
    pub(crate) name: String,
    pub(crate) object_type: String,
    pub(crate) pinned: bool,
    pub(super) baseline: GraphEdit,
    /// Peer saves update the incident view, never the optimistic save guard.
    pub(super) peer_edges: Option<HashMap<EdgeKey, Edge>>,
    pub(super) relationship_notice: Option<String>,
    pub(super) save_error: Option<String>,
    pub(crate) edited_values: HashMap<String, serde_json::Value>,
    pub(crate) dirty: bool,
    pub(crate) current_page: usize,
    /// Text field entities for the form — keyed by field name.
    pub(crate) field_entities: HashMap<String, Entity<TextFieldView>>,

    pub(super) browser: super::directed::Browser,
    pub(super) relationship: Option<super::directed::Form>,
    pub(super) return_focus: Option<(String, gpui::FocusHandle)>,
    pub(super) item_forms: HashMap<String, super::items::ItemForm>,
    pub(super) array_fields: HashMap<String, Vec<Option<super::ArrayItem>>>,

    // ── Edge editing state ────────────────────────────────────────────────
    /// The edges as currently edited by the user (may contain incomplete rows).
    pub(crate) edited_edges: Vec<EditableEdge>,
    /// Text field entities for each edge's type string, indexed in parallel
    /// with `edited_edges`.
    pub(crate) edge_type_entities: Vec<Entity<TextFieldView>>,

    /// Which sub-tab (Properties or Edges) is currently visible.
    pub(crate) active_subtab: SubTab,
}

impl EditorTab {
    pub(super) fn from_edit(baseline: GraphEdit) -> Self {
        let meta = &baseline.node;
        let is_new = baseline.original().is_none();
        let ontology = baseline.ontology();
        let mut edited_values =
            HashMap::from([("name".into(), serde_json::Value::String(meta.name.clone()))]);
        if let Some(properties) = meta.properties.as_object() {
            for (key, value) in properties {
                if key != "name" {
                    edited_values.insert(key.clone(), value.clone());
                }
            }
        }
        // Never inject undeclared properties (notably an empty tags array)
        // into a governed draft. Authored values above are always retained.
        let selected = ontology.object(&meta.object_type, meta.schema_name.as_deref());
        let tags = selected.and_then(|s| s.definition.properties.get("tags"));
        if ontology.is_empty()
            || tags.is_some_and(|p| matches!(p.property_type, PropertyType::Array(_)))
        {
            edited_values
                .entry("tags".into())
                .or_insert(serde_json::Value::Array(vec![]));
        }
        if ontology.is_empty() {
            edited_values
                .entry("description".into())
                .or_insert(serde_json::Value::String(String::new()));
        }
        Self {
            node_id: meta.id,
            draft_group: None,
            name: meta.name.clone(),
            object_type: meta.object_type.clone(),
            pinned: is_new,
            baseline,
            peer_edges: None,
            relationship_notice: None,
            edited_values,
            save_error: None,
            dirty: is_new,
            current_page: 0,
            field_entities: HashMap::new(),
            browser: Default::default(),
            relationship: None,
            return_focus: None,
            item_forms: HashMap::new(),
            array_fields: HashMap::new(),
            edited_edges: Vec::new(),
            edge_type_entities: Vec::new(),
            active_subtab: SubTab::default(),
        }
    }

    pub(super) fn visibility(&self, field: &str) -> &'static str {
        use u_forge_core::schema::Visibility;
        match self
            .baseline
            .ontology()
            .property_visibility(&self.baseline.node, field)
        {
            Some(Visibility::Private) => "Private",
            Some(Visibility::Public) => "Public",
            None => "Unmarked",
        }
    }

    /// Build the ordered list of field specs from the schema + edited values.
    pub(crate) fn field_specs(&self) -> Vec<FieldSpec> {
        let mut specs = Vec::new();

        // 1. name — always first
        specs.push(FieldSpec {
            key: "name".into(),
            label: "Name".into(),
            required: true,
            multiline: false,
            field_kind: PropertyType::String,
        });

        let selected = self
            .baseline
            .ontology()
            .object(&self.object_type, self.baseline.node.schema_name.as_deref());
        let schema = selected.map(|s| s.definition);
        // Keep the conventional order without inventing fields or overriding
        // the selected definition's type or requiredness. Preserve extra
        // authored values even when the binding can no longer be resolved.
        let mut keys = self
            .edited_values
            .keys()
            .chain(schema.into_iter().flat_map(|s| s.properties.keys()))
            .filter(|key| key.as_str() != "name")
            .collect::<Vec<_>>();
        let required = |key: &String| schema.is_some_and(|s| s.required_properties.contains(key));
        keys.sort_by_key(|key| {
            let rank = match key.as_str() {
                "description" => 0,
                "tags" => 4,
                _ if required(key) => 1,
                _ if schema.is_some_and(|s| s.properties.contains_key(*key)) => 2,
                _ => 3,
            };
            (rank, key.as_str())
        });
        keys.dedup();
        for key in keys {
            if self
                .baseline
                .ontology()
                .id_fields(&self.object_type, self.baseline.node.schema_name.as_deref())
                .any(|(_, p)| p.field == *key || p.evidence.as_ref() == Some(key))
            {
                continue;
            }
            let property = schema.and_then(|s| s.properties.get(key));
            let field_kind = match property.map(|p| &p.property_type) {
                Some(PropertyType::Object(_)) => PropertyType::String,
                Some(kind) => kind.clone(),
                None if key == "description" => PropertyType::Text,
                None if key == "tags" => PropertyType::Array(Box::new(PropertyType::String)),
                None => PropertyType::String,
            };
            specs.push(FieldSpec {
                key: key.clone(),
                label: match key.as_str() {
                    "description" => "Description".into(),
                    "tags" => "Tags".into(),
                    _ => key.replace('_', " "),
                },
                required: required(key),
                multiline: matches!(
                    field_kind,
                    PropertyType::String | PropertyType::Text | PropertyType::Reference(_)
                ),
                field_kind,
            });
        }

        specs
    }

    /// Recompute the dirty flag by comparing edited_values and edited_edges
    /// against their original counterparts.
    pub(crate) fn recompute_dirty(&mut self) {
        self.save_error = None;
        // Removing, relabeling or retargeting a row also withdraws its
        // confirmation. A later choice must be confirmed independently.
        let withdrawn: Vec<_> = self
            .baseline
            .confirmations()
            .iter()
            .filter(|(label, target)| {
                !self.edited_edges.iter().any(|row| {
                    row.from == Some(self.node_id)
                        && row.to == Some(**target)
                        && row.edge_type == **label
                })
            })
            .map(|(label, _)| label.clone())
            .collect();
        for label in withdrawn {
            self.baseline.confirm_field(&label, None);
        }
        let orig = &self.baseline.node;
        let vals = &self.edited_values;

        // ── Property dirty checks ─────────────────────────────────────────

        let name_changed = vals.get("name").and_then(|v| v.as_str()) != Some(orig.name.as_str());

        // Only name lives outside the property map. Even tags and description
        // can be arbitrary typed properties in the selected schema.
        let props_changed = vals.iter().any(|(key, edited)| {
            key != "name"
                && match orig.properties.get(key) {
                    None | Some(serde_json::Value::Null) => !is_empty_control(key, edited),
                    Some(original) => !values_equal(original, edited),
                }
        });
        let props_removed = orig.properties.as_object().is_some_and(|properties| {
            properties
                .iter()
                .any(|(key, original)| !vals.contains_key(key) && !is_empty_control(key, original))
        });

        self.dirty = self.baseline.original().is_none()
            || self.baseline.original().is_some_and(|saved| {
                saved.node().visibility_overrides != orig.visibility_overrides
            })
            || !self.baseline.confirmations().is_empty()
            || self.relationship.is_some()
            || !self.baseline.edges.is_empty()
            || name_changed
            || props_changed
            || props_removed
            || self.are_edges_dirty();
        if self.dirty {
            self.pinned = true;
        }
    }

    fn are_edges_dirty(&self) -> bool {
        let Some(snapshot) = self.baseline.original() else {
            return true;
        };
        self.edited_edges.len()
            != snapshot
                .edges()
                .keys()
                .filter(|k| {
                    !k.is_anchored()
                        && !super::directed::exact(&self.baseline, k.edge_type.as_str())
                })
                .count()
            || self
                .edited_edges
                .iter()
                .any(|row| row.original_key.is_none() || row.key() != row.original_key)
    }
}

#[cfg(test)]
mod tests {
    use super::{EditableEdge, EditorTab};
    use u_forge_core::{KnowledgeGraph, ObjectMetadata};

    #[test]
    fn unfinished_relationships_are_dirty_even_before_other_edits() {
        let temp = tempfile::tempdir().unwrap();
        let graph = KnowledgeGraph::new(temp.path()).unwrap();
        let id = graph
            .add_object(ObjectMetadata::new("Service".into(), "Store".into()))
            .unwrap();
        let mut tab = EditorTab::from_edit(graph.begin_patch(id).unwrap());
        tab.edited_edges.push(EditableEdge::empty());
        tab.recompute_dirty();
        assert!(tab.dirty && tab.pinned);
    }
}
