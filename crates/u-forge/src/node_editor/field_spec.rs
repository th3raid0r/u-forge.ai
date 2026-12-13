use std::collections::HashMap;
use std::sync::Arc;

use gpui::Entity;
use u_forge_core::{Edge, EffectiveOntology, ObjectId, ObjectMetadata, PropertyType};

use crate::text_field::TextFieldView;

// ── Constants ─────────────────────────────────────────────────────────────────

/// Target column width for the multi-column form layout.
pub(crate) const COLUMN_W: f32 = 300.0;

/// Non-control height of a single-line form field (label + gap).
const FIELD_CHROME_H: f32 = 24.0;

/// Baseline height of a multiline form field at the legacy 28 px control size.
const FIELD_H_MULTI_BASE: f32 = 104.0;

/// Height of the "EDGES" section header.
pub(crate) const EDGE_SECTION_HEADER_H: f32 = 28.0;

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

// ── Edge editing types ────────────────────────────────────────────────────────

/// An edge being edited in the node editor.
///
/// Unlike the core `Edge` type this uses `Option<ObjectId>` for endpoints
/// because a freshly-added row starts with both endpoints unset until the user
/// picks nodes from the dropdowns.
pub(crate) struct EditableEdge {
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
            from: None,
            to: None,
            edge_type: String::new(),
            from_name: String::new(),
            to_name: String::new(),
        }
    }

    /// Return `true` when both endpoints are set and the edge type is non-empty
    /// — i.e. the edge is complete enough to persist.
    pub(crate) fn is_complete(&self) -> bool {
        self.from.is_some() && self.to.is_some() && !self.edge_type.trim().is_empty()
    }
}

// ── Editor tab ────────────────────────────────────────────────────────────────

/// A single editor tab representing one node being edited.
pub(crate) struct EditorTab {
    pub(crate) node_id: ObjectId,
    pub(crate) name: String,
    #[allow(dead_code)]
    pub(crate) object_type: String,
    pub(crate) pinned: bool,
    pub(crate) original: ObjectMetadata,
    pub(crate) edited_values: HashMap<String, serde_json::Value>,
    ontology: Arc<EffectiveOntology>,
    pub(crate) dirty: bool,
    pub(crate) current_page: usize,
    /// Text field entities for the form — keyed by field name.
    pub(crate) field_entities: HashMap<String, Entity<TextFieldView>>,

    // ── Edge editing state ────────────────────────────────────────────────
    /// The edges as currently edited by the user (may contain incomplete rows).
    pub(crate) edited_edges: Vec<EditableEdge>,
    /// The edges as they were when the tab was opened — used for dirty tracking.
    pub(crate) original_edges: Vec<Edge>,
    /// Text field entities for each edge's type string, indexed in parallel
    /// with `edited_edges`.
    pub(crate) edge_type_entities: Vec<Entity<TextFieldView>>,

    // ── New-node lifecycle ────────────────────────────────────────────────
    /// `true` when this tab was created via the node-panel "+" button and has
    /// not yet been saved with a non-empty name.  On save, tabs that are still
    /// `is_new` **and** have an empty name are discarded and the DB record is
    /// deleted.
    pub(crate) is_new: bool,

    /// Which sub-tab (Properties or Edges) is currently visible.
    pub(crate) active_subtab: SubTab,
}

impl EditorTab {
    pub(super) fn from_metadata(
        meta: ObjectMetadata,
        is_new: bool,
        ontology: Arc<EffectiveOntology>,
    ) -> Self {
        let mut edited_values =
            HashMap::from([("name".into(), serde_json::Value::String(meta.name.clone()))]);
        if let Some(properties) = meta.properties.as_object() {
            for (key, value) in properties {
                if !key.eq_ignore_ascii_case("name") {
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
            name: meta.name.clone(),
            object_type: meta.object_type.clone(),
            pinned: is_new,
            original: meta,
            edited_values,
            ontology,
            dirty: is_new,
            current_page: 0,
            field_entities: HashMap::new(),
            edited_edges: Vec::new(),
            original_edges: Vec::new(),
            edge_type_entities: Vec::new(),
            is_new,
            active_subtab: SubTab::default(),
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

        let selected = self.ontology.object(
            &self.original.object_type,
            self.original.schema_name.as_deref(),
        );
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
        let orig = &self.original;
        let vals = &self.edited_values;

        // ── Property dirty checks ─────────────────────────────────────────

        let name_changed = vals.get("name").and_then(|v| v.as_str()) != Some(orig.name.as_str());

        // Treat empty string the same as None for description comparison.
        let edited_desc = vals
            .get("description")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        let orig_desc = orig
            .properties
            .get("description")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        let desc_changed = edited_desc != orig_desc;

        let mut props_changed = false;
        if let Some(orig_obj) = orig.properties.as_object() {
            for (k, v) in vals.iter() {
                if k == "name" || k == "description" || k == "tags" {
                    continue;
                }
                // Treat empty string as equivalent to missing/null.
                let edited_empty = v.as_str().is_some_and(|s| s.is_empty()) || v.is_null();
                match orig_obj.get(k) {
                    Some(orig_v) if values_equal(orig_v, v) => {}
                    None | Some(&serde_json::Value::Null) if edited_empty => {}
                    _ => {
                        props_changed = true;
                        break;
                    }
                }
            }
            // Check if original has keys not present in edited_values
            // (skip keys whose original value is null/empty — they match absence).
            if !props_changed {
                for (k, v) in orig_obj.iter() {
                    if vals.contains_key(k) {
                        continue;
                    }
                    let orig_empty = v.as_str().is_some_and(|s| s.is_empty()) || v.is_null();
                    if !orig_empty {
                        props_changed = true;
                        break;
                    }
                }
            }
        }

        let tags_changed = {
            let edited_tags: Vec<String> = vals
                .get("tags")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let orig_tags: Vec<String> = orig
                .properties
                .get("tags")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            edited_tags != orig_tags
        };

        // ── Edge dirty check ──────────────────────────────────────────────

        let edges_changed = self.are_edges_dirty();

        // ── New-node tabs are always dirty so they participate in save. ───

        self.dirty = self.is_new
            || name_changed
            || desc_changed
            || props_changed
            || tags_changed
            || edges_changed;
        if self.dirty {
            self.pinned = true;
        }
    }

    /// Compare `edited_edges` against `original_edges` to decide if edges
    /// have been modified.
    ///
    fn are_edges_dirty(&self) -> bool {
        relationships_are_dirty(&self.edited_edges, &self.original_edges)
    }
}

fn relationships_are_dirty(edited_edges: &[EditableEdge], original_edges: &[Edge]) -> bool {
    // An unfinished row is user work, not a disposable placeholder. Marking it
    // dirty pins a preview tab and lets the save path explain what is missing.
    if edited_edges.iter().any(|edge| !edge.is_complete()) {
        return true;
    }

    // Collect the set of complete edited edges as (from, to, type) tuples.
    let edited_set: Vec<(ObjectId, ObjectId, &str)> = edited_edges
        .iter()
        .map(|e| (e.from.unwrap(), e.to.unwrap(), e.edge_type.trim()))
        .collect();

    let orig_set: Vec<(ObjectId, ObjectId, &str)> = original_edges
        .iter()
        .map(|e| (e.from, e.to, e.edge_type.as_str()))
        .collect();

    if edited_set.len() != orig_set.len() {
        return true;
    }

    // Order-independent comparison: every original edge must appear in
    // edited and vice-versa.
    for triple in &orig_set {
        if !edited_set.contains(triple) {
            return true;
        }
    }
    for triple in &edited_set {
        if !orig_set.contains(triple) {
            return true;
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::{EditableEdge, relationships_are_dirty};

    #[test]
    fn unfinished_relationships_are_dirty_even_before_other_edits() {
        assert!(relationships_are_dirty(&[EditableEdge::empty()], &[]));
    }
}
