//! Immutable selection over one active set of schema definitions. No validation policy here.
use super::compiled::compile;
use super::relationship::{IdField, compile_pairs};
use super::{EdgeTypeSchema, ObjectTypeSchema, SchemaDefinition};
use anyhow::{Context, Result};
use jsonschema::Validator;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// A label's definition and the namespace/revision that supplied it. The
/// reference is valid for this snapshot, even if a later save reuses the
/// same schema ID and version.
#[derive(Debug)]
pub struct Selected<'a, T> {
    pub schema: &'a SchemaDefinition,
    pub definition: &'a T,
    pub pairs: &'a [IdField],
    pub(crate) validator: &'a Validator,
}

/// A namespace is immutable. Replacing it (even with reused IDs and versions)
/// always builds new validators, while untouched namespaces stay shared.
#[derive(Debug)]
struct Revision {
    schema: Arc<SchemaDefinition>,
    objects: HashMap<String, Validator>,
    edges: HashMap<String, Validator>,
    pairs: HashMap<String, Vec<IdField>>,
}

impl Revision {
    fn compile(schema: Arc<SchemaDefinition>) -> Result<Arc<Self>> {
        schema.check_anchor_definitions()?;
        schema.check_rules()?;
        let mut objects = HashMap::new();
        let mut edges = HashMap::new();
        let mut pairs = HashMap::new();
        for (label, object) in &schema.object_types {
            let validator = compile(&object.properties, &object.required_properties)
                .with_context(|| format!("Invalid object {}/{label}", schema.name))?;
            objects.insert(label.clone(), validator);
        }
        for (label, edge) in &schema.edge_types {
            let required = edge.properties.iter().filter_map(|(k, p)| {
                (edge.rule.is_some() && p.validation.as_ref().is_some_and(|v| v.required))
                    .then_some(k)
            });
            let validator = super::compiled::compile_fields(&edge.properties, required)
                .with_context(|| format!("Invalid edge {}/{label}", schema.name))?;
            pairs.insert(label.clone(), compile_pairs(&schema, label)?);
            edges.insert(label.clone(), validator);
        }
        Ok(Arc::new(Self {
            schema,
            pairs,
            objects,
            edges,
        }))
    }
}

/// Published by `SchemaManager` on open and when the active set changes.
/// The indexes share definitions; no property trees are copied on lookup.
#[derive(Debug, Default)]
pub struct EffectiveOntology {
    schemas: HashMap<String, Arc<Revision>>,
    objects: BTreeMap<String, Vec<Arc<Revision>>>,
    edges: BTreeMap<String, Arc<Revision>>,
}

impl EffectiveOntology {
    /// Resolve against this snapshot's exact binding. A missing declaration
    /// cannot be made public by a stale choice.
    pub fn property_visibility(
        &self,
        node: &crate::ObjectMetadata,
        key: &str,
    ) -> Option<super::Visibility> {
        let selected = self.object(&node.object_type, node.schema_name.as_deref())?;
        let field = selected.definition.properties.get(key)?;
        node.visibility_overrides
            .get(key)
            .copied()
            .or(field.visibility)
    }

    pub(crate) fn new(definitions: Vec<SchemaDefinition>) -> Result<Self> {
        let mut schemas = HashMap::new();
        for schema in definitions {
            schemas.insert(schema.name.clone(), Revision::compile(Arc::new(schema))?);
        }
        Ok(Self::index(schemas))
    }

    fn index(schemas: HashMap<String, Arc<Revision>>) -> Self {
        let mut ordered: Vec<_> = schemas.values().collect();
        ordered.sort_by_key(|schema| match schema.schema.name.as_str() {
            "imported_schemas" => (0, ""),
            "default" => (1, ""),
            name => (2, name),
        });
        let mut objects = BTreeMap::<_, Vec<_>>::new();
        let mut edges = BTreeMap::new();
        for schema in ordered {
            for label in schema.objects.keys() {
                objects
                    .entry(label.clone())
                    .or_default()
                    .push(schema.clone());
            }
            for label in schema.edges.keys() {
                edges.entry(label.clone()).or_insert_with(|| schema.clone());
            }
        }
        Self {
            schemas,
            objects,
            edges,
        }
    }

    pub(crate) fn definitions(&self) -> impl Iterator<Item = &SchemaDefinition> {
        self.schemas
            .values()
            .map(|revision| revision.schema.as_ref())
    }

    pub(crate) fn replacing(
        &self,
        name: &str,
        replacement: Option<Arc<SchemaDefinition>>,
    ) -> Result<Self> {
        let mut schemas = self.schemas.clone();
        if let Some(schema) = replacement {
            schemas.insert(name.to_owned(), Revision::compile(schema)?);
        } else {
            schemas.remove(name);
        }
        Ok(Self::index(schemas))
    }

    pub(crate) fn schema(&self, name: &str) -> Option<Arc<SchemaDefinition>> {
        self.schemas
            .get(name)
            .map(|revision| revision.schema.clone())
    }

    /// IDs, versions and timestamps can all be reused on replacement. Compare
    /// the complete namespace set and definitions, independent of map order.
    pub(crate) fn matches_definitions(&self, definitions: &[SchemaDefinition]) -> bool {
        definitions.len() == self.schemas.len()
            && definitions.iter().all(|schema| {
                self.schemas
                    .get(&schema.name)
                    .map(|revision| revision.schema.as_ref())
                    == Some(schema)
            })
    }

    /// Even an empty persisted namespace enforces strict writes.
    pub fn is_empty(&self) -> bool {
        self.schemas.is_empty()
    }

    /// Explicit bindings are exact: neither a missing namespace nor a
    /// missing type in that namespace may fall back to another definition.
    pub fn object(
        &self,
        label: &str,
        binding: Option<&str>,
    ) -> Option<Selected<'_, ObjectTypeSchema>> {
        let schema = match binding {
            Some(name) => self.schemas.get(name)?,
            None => self.objects.get(label)?.first()?,
        };
        Some(Selected {
            schema: &schema.schema,
            definition: schema.schema.object_types.get(label)?,
            pairs: &[],
            validator: &schema.objects[label],
        })
    }

    /// Edges have no namespace binding, even between two bound nodes.
    pub fn edge(&self, label: &str) -> Option<Selected<'_, EdgeTypeSchema>> {
        self.edge_bound(label, &self.edges.get(label)?.schema.name)
    }

    pub(super) fn edge_bound(
        &self,
        label: &str,
        name: &str,
    ) -> Option<Selected<'_, EdgeTypeSchema>> {
        let schema = self.schemas.get(name)?;
        Some(Selected {
            schema: &schema.schema,
            definition: schema.schema.edge_types.get(label)?,
            pairs: &schema.pairs[label],
            validator: &schema.edges[label],
        })
    }

    pub fn object_names(&self) -> impl ExactSizeIterator<Item = &str> {
        self.objects.keys().map(String::as_str)
    }

    pub fn edge_names(&self) -> impl ExactSizeIterator<Item = &str> {
        self.edges.keys().map(String::as_str)
    }

    /// All representable object bindings, unbound selection first. Keep
    /// collisions together when presenting the rules for one label.
    pub fn object_variants<'a>(
        &'a self,
        label: &'a str,
    ) -> impl ExactSizeIterator<Item = Selected<'a, ObjectTypeSchema>> {
        self.objects
            .get(label)
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .map(move |schema| Selected {
                schema: &schema.schema,
                definition: &schema.schema.object_types[label],
                pairs: &[],
                validator: &schema.objects[label],
            })
    }
}

impl TryFrom<SchemaDefinition> for EffectiveOntology {
    type Error = anyhow::Error;
    fn try_from(schema: SchemaDefinition) -> Result<Self> {
        Self::new(vec![schema])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::PropertySchema;

    #[test]
    fn validators_follow_namespace_and_revision_not_label_or_version() {
        let mut schema = SchemaDefinition::new("default".into(), "1".into(), String::new());
        schema.add_object_type(
            "record".into(),
            ObjectTypeSchema::new("record".into(), String::new()).with_property(
                "$ref".into(),
                PropertySchema::reference("file:///world-label"),
            ),
        );
        let old = EffectiveOntology::try_from(schema.clone()).unwrap();
        let first = old.object("record", None).unwrap();
        assert!(
            first
                .validator
                .is_valid(&serde_json::json!({"$ref":"https://example.invalid/label"}))
        );
        let mut other = schema.clone();
        other.name = "imported_schemas".into();
        let combined = old
            .replacing(&other.name, Some(Arc::new(other.clone())))
            .unwrap();
        let unbound = combined.object("record", None).unwrap();
        let bound = combined.object("record", Some("default")).unwrap();
        assert!(std::ptr::eq(first.validator, bound.validator));
        assert!(!std::ptr::eq(unbound.validator, bound.validator));
        let variants = combined.object_variants("record").collect::<Vec<_>>();
        assert!(std::ptr::eq(variants[0].validator, unbound.validator));
        assert!(std::ptr::eq(variants[1].validator, bound.validator));
        schema
            .object_types
            .get_mut("record")
            .unwrap()
            .properties
            .insert("$ref".into(), PropertySchema::boolean("flag"));
        let changed = combined
            .replacing("default", Some(Arc::new(schema)))
            .unwrap();
        let next = changed.object("record", Some("default")).unwrap();
        assert!(!std::ptr::eq(next.validator, bound.validator));
        let value = serde_json::json!({"$ref":true});
        assert!(next.validator.is_valid(&value));
        assert!(!bound.validator.is_valid(&value));
    }
}
