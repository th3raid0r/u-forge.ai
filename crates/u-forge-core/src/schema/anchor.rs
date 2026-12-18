//! An embedded endpoint is selected by its owner's schema, collection and
//! literal item key. No node, metadata convention or text matching is involved.
use super::{EffectiveOntology, ObjectTypeSchema, PropertyIssue, PropertyType, SchemaDefinition};
use crate::{Edge, EdgeAnchor, ObjectMetadata};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AnchorDefinition {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired: Option<String>,
}

/// One exact directed pair, declared on the source object type. An absent
/// collection means the node itself, not a wildcard over its collections.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AnchoredRelationship {
    pub edge_type: String,
    pub target_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_collection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_collection: Option<String>,
}

impl SchemaDefinition {
    pub(super) fn check_anchor_definitions(&self) -> Result<()> {
        let mut labels = HashSet::new();
        for (name, object) in &self.object_types {
            for (collection, anchor) in &object.anchors {
                let fields = match object.properties.get(collection).map(|p| &p.property_type) {
                    Some(PropertyType::Array(item)) => match item.as_ref() {
                        PropertyType::Object(fields) => Some(fields),
                        _ => None,
                    },
                    _ => None,
                }
                .with_context(|| {
                    format!("{name}.{collection}: anchors require an array of objects")
                })?;
                ensure!(
                    !collection.trim().is_empty()
                        && !anchor.key.trim().is_empty()
                        && fields
                            .get(&anchor.key)
                            .is_some_and(|p| p.property_type == PropertyType::String
                                && p.validation.as_ref().is_some_and(|v| v.required)),
                    "{name}.{collection}: anchor key '{}' must be a required string",
                    anchor.key
                );
                if let Some(retired) = &anchor.retired {
                    ensure!(
                        !retired.trim().is_empty()
                            && fields
                                .get(retired)
                                .is_some_and(|p| p.property_type == PropertyType::Boolean),
                        "{name}.{collection}: retirement field '{retired}' must be boolean"
                    );
                }
            }
            let mut pairs = HashSet::new();
            for rule in &object.anchored_edges {
                let label = &rule.edge_type;
                let target = self.object_types.get(&rule.target_type).with_context(|| {
                    format!("{name}.{label}: unknown target type {}", rule.target_type)
                })?;
                ensure!(
                    !label.trim().is_empty()
                        && self.edge_types.contains_key(label)
                        && pairs.insert(rule)
                        && (rule.source_collection.is_some() || rule.target_collection.is_some())
                        && rule
                            .source_collection
                            .as_ref()
                            .is_none_or(|c| object.anchors.contains_key(c))
                        && rule
                            .target_collection
                            .as_ref()
                            .is_none_or(|c| target.anchors.contains_key(c)),
                    "{name}.{label}: invalid or duplicate anchored endpoint pair"
                );
                labels.insert(label);
            }
        }
        for (name, edge) in &self.edge_types {
            ensure!(
                !edge.anchor_only || labels.contains(name),
                "{name}: missing anchored endpoint declaration"
            );
        }
        for object in self.object_types.values() {
            for rel in object
                .properties
                .values()
                .filter_map(|p| p.relationship.as_ref())
            {
                ensure!(
                    rel.inverse_label.is_none() || !labels.contains(&rel.edge_type),
                    "{}: ID fields cannot share an anchored relationship",
                    rel.edge_type
                );
            }
        }
        Ok(())
    }
}

impl ObjectTypeSchema {
    pub(super) fn check_anchor_keys(
        &self,
        properties: &Map<String, Value>,
        errors: &mut Vec<PropertyIssue>,
    ) {
        for (collection, anchor) in &self.anchors {
            let Some(items) = properties.get(collection).and_then(Value::as_array) else {
                continue;
            };
            let mut keys = HashSet::new();
            for (i, item) in items.iter().enumerate() {
                // Requiredness and type are already enforced by the property validator.
                if let Some(key) = item.get(&anchor.key).and_then(Value::as_str)
                    && (key.trim().is_empty() || !keys.insert(key))
                {
                    errors.push(PropertyIssue::ValidationFailed {
                        key: format!("{collection}[{i}].{}", anchor.key),
                        message: "Anchor key must be nonblank and unique within this collection"
                            .into(),
                    });
                }
            }
        }
    }
}

/// A bulk read validates every owner first, then resolves references against
/// this exact snapshot without scanning a collection once per incoming edge.
#[derive(Default)]
pub(crate) struct AnchorIndex<'a>(HashSet<(crate::ObjectId, &'a str, &'a str)>);

impl<'a> AnchorIndex<'a> {
    pub(crate) fn add(
        &mut self,
        view: &'a EffectiveOntology,
        node: &'a ObjectMetadata,
    ) -> Result<()> {
        let owner = view.owner(node)?;
        for (collection, anchor) in &owner.definition.anchors {
            if let Some(items) = node.properties[collection].as_array() {
                for item in items {
                    let key = item[&anchor.key].as_str().context("Missing anchor key")?;
                    ensure!(
                        self.0.insert((node.id, collection, key)),
                        "Duplicate anchor key"
                    );
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(crate) enum AnchorCheck<'a> {
    New,
    Retained,
    Snapshot(&'a AnchorIndex<'a>),
}

impl EffectiveOntology {
    fn owner<'a>(&'a self, node: &ObjectMetadata) -> Result<super::Selected<'a, ObjectTypeSchema>> {
        self.object(&node.object_type, node.schema_name.as_deref())
            .with_context(|| format!("No anchor schema for {} [{}]", node.object_type, node.id))
    }

    /// Resolve against the supplied node snapshot, including historical items.
    pub fn anchor_item<'a>(
        &self,
        node: &'a ObjectMetadata,
        anchor: &EdgeAnchor,
    ) -> Result<&'a Value> {
        let (collection, key) = EdgeAnchor::columns(Some(anchor))?;
        let owner = self.owner(node)?;
        let definition = owner
            .definition
            .anchors
            .get(collection)
            .with_context(|| format!("Undeclared anchor collection {collection}"))?;
        let mut matches = node
            .properties
            .get(collection)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|item| item.get(&definition.key).and_then(Value::as_str) == Some(key));
        let item = matches
            .next()
            .with_context(|| format!("Missing anchor {}.{collection}[{key}]", node.id))?;
        ensure!(
            matches.next().is_none(),
            "Duplicate anchor {}.{collection}[{key}]",
            node.id
        );
        Ok(item)
    }

    pub(crate) fn check_anchor_endpoints(
        &self,
        edge: &Edge,
        source: &ObjectMetadata,
        target: &ObjectMetadata,
        check: AnchorCheck<'_>,
    ) -> Result<()> {
        let selected = self
            .edge(edge.edge_type.as_str())
            .context("Unknown anchored relationship")?;
        let from = self.owner(source)?;
        let to = self.owner(target)?;
        ensure!(
            edge.from == source.id
                && edge.to == target.id
                && from.schema.name == selected.schema.name
                && to.schema.name == selected.schema.name
                && (selected
                    .definition
                    .rule
                    .as_ref()
                    .is_some_and(|rule| rule.allows(
                        &source.object_type,
                        edge.from_anchor.as_ref().map(|a| a.collection.as_str()),
                        &target.object_type,
                        edge.to_anchor.as_ref().map(|a| a.collection.as_str())
                    ))
                    || from.definition.anchored_edges.iter().any(|rule| {
                        rule.edge_type == edge.edge_type.as_str()
                            && rule.target_type == target.object_type
                            && rule.source_collection.as_deref()
                                == edge.from_anchor.as_ref().map(|a| a.collection.as_str())
                            && rule.target_collection.as_deref()
                                == edge.to_anchor.as_ref().map(|a| a.collection.as_str())
                    })),
            "Undeclared {}endpoint pair for {}",
            if edge.is_anchored() { "anchored " } else { "" },
            edge.edge_type
        );
        for (node, schema, anchor) in [
            (source, from, &edge.from_anchor),
            (target, to, &edge.to_anchor),
        ] {
            if let Some(anchor) = anchor {
                if let AnchorCheck::Snapshot(index) = check {
                    ensure!(
                        index
                            .0
                            .contains(&(node.id, &anchor.collection, &anchor.key)),
                        "Missing anchor {}.{}[{}]",
                        node.id,
                        anchor.collection,
                        anchor.key
                    );
                    continue;
                }
                let item = self.anchor_item(node, anchor)?;
                let retired = schema.definition.anchors[&anchor.collection]
                    .retired
                    .as_ref();
                ensure!(
                    matches!(check, AnchorCheck::Retained)
                        || !retired.is_some_and(|field| item[field] == true),
                    "Cannot link to retired anchor {}.{}[{}]",
                    node.id,
                    anchor.collection,
                    anchor.key
                );
            }
        }
        Ok(())
    }

    pub(crate) fn check_anchor_owner(
        &self,
        before: &Self,
        old_node: &ObjectMetadata,
        new_node: &ObjectMetadata,
        anchor: &EdgeAnchor,
    ) -> Result<()> {
        let old = before.owner(old_node)?;
        let new = self.owner(new_node)?;
        ensure!(
            old.schema.name == new.schema.name
                && old.definition.anchors.get(&anchor.collection)
                    == new.definition.anchors.get(&anchor.collection),
            "Cannot reinterpret a referenced anchor collection: {}.{}",
            new_node.id,
            anchor.collection
        );
        Ok(())
    }

    pub(crate) fn check_anchor_transition(
        &self,
        before: &Self,
        edge: &Edge,
        source: &ObjectMetadata,
        target: &ObjectMetadata,
    ) -> Result<()> {
        for (node, anchor) in [(source, &edge.from_anchor), (target, &edge.to_anchor)] {
            if let Some(anchor) = anchor {
                self.check_anchor_owner(before, node, node, anchor)?;
            }
        }
        Ok(())
    }
}
