//! Exact directed endpoint tuples and one payload contract per namespace/label.
use super::{EdgeTypeSchema, PropertySchema, PropertyType, SchemaDefinition, SchemaIngestion};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    Public,
    Private,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outgoing {
    One,
    #[default]
    Many,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Endpoint {
    pub target_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_collection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_collection: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Disclosure {
    pub message: String,
    pub when: Option<String>,
}

/// Parent end of a plain same-type link for Universe panel presentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ParentDirection {
    Source,
    Target,
}

/// Grouped by source type. A missing collection selects only the plain owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EdgeRule {
    pub endpoints: BTreeMap<String, Vec<Endpoint>>,
    pub cardinality: Outgoing,
    pub inverse_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_direction: Option<ParentDirection>,
    pub visibility: Option<Visibility>,
    pub disclosure: Option<Disclosure>,
}

impl EdgeRule {
    /// Stable display text for schema previews and budgeted discovery.
    pub fn display_pairs(&self) -> String {
        let endpoint = |name: &str, collection: Option<&str>| match collection {
            Some(c) => format!("{name}.{c}[]"),
            None => name.to_owned(),
        };
        self.endpoints
            .iter()
            .flat_map(|(source, pairs)| {
                pairs.iter().map(move |p| {
                    format!(
                        "{} → {}",
                        endpoint(source, p.source_collection.as_deref()),
                        endpoint(&p.target_type, p.target_collection.as_deref())
                    )
                })
            })
            .collect::<Vec<_>>()
            .join("; ")
    }

    pub fn allows(&self, source: &str, from: Option<&str>, target: &str, to: Option<&str>) -> bool {
        self.endpoints.get(source).is_some_and(|pairs| {
            pairs.iter().any(|p| {
                p.target_type == target
                    && p.source_collection.as_deref() == from
                    && p.target_collection.as_deref() == to
            })
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Declaration {
    endpoints: Vec<Endpoint>,
    #[serde(default)]
    description: String,
    inverse_label: Option<String>,
    parent_direction: Option<ParentDirection>,
    #[serde(default)]
    cardinality: Outgoing,
    #[serde(default)]
    properties: BTreeMap<String, Value>,
    visibility: Option<Visibility>,
    disclosure: Option<Disclosure>,
}

impl SchemaIngestion {
    pub(super) fn add_rules(
        schema: &mut SchemaDefinition,
        source: &str,
        rules: BTreeMap<String, Value>,
    ) -> Result<()> {
        for (label, value) in rules {
            let path = format!("{source}.edgeRules.{label}");
            ensure!(
                value.is_object()
                    && value["endpoints"]
                        .as_array()
                        .is_some_and(|a| a.iter().all(Value::is_object))
                    && value.get("disclosure").is_none_or(Value::is_object)
                    && value.get("visibility").is_none_or(Value::is_string)
                    && value["endpoints"]
                        .as_array()
                        .is_some_and(|pairs| pairs.iter().all(|pair| [
                            "sourceCollection",
                            "targetCollection"
                        ]
                        .iter()
                        .all(|key| pair.get(key).is_none_or(Value::is_string)))),
                "{path}: expected named fields"
            );
            let mut d: Declaration = serde_json::from_value(value).with_context(|| path.clone())?;
            let mut edge = EdgeTypeSchema::new(label.clone(), d.description);
            for (key, field) in d.properties {
                let field_path = format!("{path}.properties.{key}");
                let obj = field
                    .as_object()
                    .with_context(|| format!("{field_path} must be an object"))?;
                let property = Self::convert_json_property_to_schema(&field_path, obj)?;
                edge.properties.insert(key, property);
            }
            d.endpoints.sort();
            let mut rule = EdgeRule {
                endpoints: BTreeMap::new(),
                cardinality: d.cardinality,
                inverse_label: d.inverse_label,
                parent_direction: d.parent_direction,
                visibility: d.visibility,
                disclosure: d.disclosure,
            };
            if let Some(previous) = schema.edge_types.get(&label) {
                let old = previous
                    .rule
                    .as_ref()
                    .context("Expected exact relationship")?;
                rule.endpoints.clone_from(&old.endpoints);
                ensure!(
                    previous.properties == edge.properties
                        && previous.description == edge.description
                        && *old == rule,
                    "{path}: conflicting relationship declarations"
                );
            }
            ensure!(
                rule.endpoints
                    .insert(source.to_owned(), d.endpoints)
                    .is_none(),
                "{path}: duplicate declaration"
            );
            edge.rule = Some(rule);
            schema.add_edge_type(label, edge);
        }
        Ok(())
    }
}

// Projection includes or withholds a whole top-level property. Typed
// definitions bypass the source parser, so reject misleading child flags here too.
fn check_visibility(field: &PropertySchema, mut path: String, top_level: bool) -> Result<()> {
    ensure!(
        top_level || field.visibility.is_none(),
        "{path}.visibility is only supported on top-level node properties"
    );
    let mut kind = &field.property_type;
    while let PropertyType::Array(item) = kind {
        path.push_str(".items");
        kind = item;
    }
    if let PropertyType::Object(children) = kind {
        for (name, child) in children {
            check_visibility(child, format!("{path}.properties.{name}"), false)?;
        }
    }
    Ok(())
}

impl SchemaDefinition {
    pub(super) fn check_rules(&self) -> Result<()> {
        for (label, object) in &self.object_types {
            for (name, field) in &object.properties {
                check_visibility(field, format!("{label}.properties.{name}"), true)?;
            }
        }
        for (label, edge) in &self.edge_types {
            for (name, field) in &edge.properties {
                check_visibility(field, format!("edgeRules.{label}.properties.{name}"), false)?;
            }
            let Some(rule) = &edge.rule else { continue };
            ensure!(
                !label.trim().is_empty()
                    && edge.name == *label
                    && !rule.endpoints.is_empty()
                    && !edge.anchor_only
                    && !edge.bidirectional
                    && edge.allowed_source_types.is_empty()
                    && edge.allowed_target_types.is_empty()
                    && !self.object_types.values().any(|o| o
                        .anchored_edges
                        .iter()
                        .any(|a| &a.edge_type == label)
                        || o.properties.values().any(|p| p
                            .relationship
                            .as_ref()
                            .is_some_and(|r| &r.edge_type == label))),
                "edgeRules.{label}: invalid or mixed relationship declaration"
            );
            for (field, p) in &edge.properties {
                ensure!(
                    !field.trim().is_empty()
                        && matches!(
                            p.property_type,
                            PropertyType::String | PropertyType::Text | PropertyType::Enum(_)
                        )
                        && p.relationship.is_none(),
                    "edgeRules.{label}.properties.{field}: expected string, text or enum without relationship"
                );
            }
            if let Some(d) = &rule.disclosure {
                ensure!(
                    rule.visibility == Some(Visibility::Private)
                        && edge
                            .properties
                            .get(&d.message)
                            .is_some_and(|p| p.validation.as_ref().is_some_and(|v| v.required))
                        && d.when
                            .as_ref()
                            .is_none_or(|k| k != &d.message && edge.properties.contains_key(k)),
                    "edgeRules.{label}.disclosure: expected private rule, required message and distinct declared time field"
                );
            }
            for (source, pairs) in &rule.endpoints {
                let path = format!("{source}.edgeRules.{label}.endpoints");
                let owner = self
                    .object_types
                    .get(source)
                    .with_context(|| path.clone())?;
                ensure!(
                    !pairs.is_empty() && pairs.windows(2).all(|w| w[0] < w[1]),
                    "{path}: missing, duplicate or unordered pairs"
                );
                for pair in pairs {
                    let target = self
                        .object_types
                        .get(&pair.target_type)
                        .with_context(|| format!("{path}: unknown target {}", pair.target_type))?;
                    ensure!(
                        pair.source_collection
                            .as_ref()
                            .is_none_or(|k| owner.anchors.contains_key(k))
                            && pair
                                .target_collection
                                .as_ref()
                                .is_none_or(|k| target.anchors.contains_key(k)),
                        "{path}: undeclared collection"
                    );
                    if rule.disclosure.is_some() {
                        ensure!(
                            pair.target_collection.is_none()
                                && pair
                                    .source_collection
                                    .as_ref()
                                    .and_then(|k| owner.properties.get(k))
                                    .and_then(|p| p.visibility)
                                    == Some(Visibility::Private),
                            "{path}: disclosure requires a private keyed source and plain recipient"
                        );
                    }
                }
            }
        }
        Ok(())
    }
}
