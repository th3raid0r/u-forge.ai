//! Immutable selection over one active set of schema definitions. No validation policy here.
use super::compiled::compile;
use super::{EdgeTypeSchema, ObjectTypeSchema, SchemaDefinition};
use anyhow::{Context, Result};
use jsonschema::Validator;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// One directed relationship field, compiled from its owning property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdField {
    pub source: String,
    pub field: String,
    pub target: String,
    pub inverse: String,
    pub evidence: Option<String>,
    pub single: bool,
}

impl IdField {
    /// Literal matches are suggestions only. Import identity resolution stays
    /// separate; even a single matching name never authorizes a write.
    pub fn review(
        &self,
        text: Option<&str>,
        targets: &[(crate::ObjectId, &str)],
        candidates: impl Iterator<Item = crate::ObjectId>,
    ) -> String {
        let mut candidates: Vec<_> = candidates.map(|id| id.to_string()).collect();
        candidates.sort();
        let status = match (text, targets, candidates.as_slice()) {
            (None, [], _) => "missing",
            (None, _, _) => "edge-only",
            (Some(_), _, [_, _, ..]) => "ambiguous",
            (Some(_), [], []) => "missing target",
            (Some(_), [], _) => "text-only",
            (Some(_), _, [id]) if targets.iter().any(|(to, _)| to.to_string() == *id) => "matching",
            _ => "conflicting",
        };
        let mut edges = targets
            .iter()
            .map(|(id, name)| format!("{name} [{id}]"))
            .collect::<Vec<_>>();
        edges.sort();
        let mut result = format!(
            "{} · {status} · edge: {}",
            self.field,
            if edges.is_empty() {
                "none".into()
            } else {
                edges.join(", ")
            }
        );
        if let Some(value) = text {
            result.push_str(&format!(
                " · original text: {value:?} · candidate IDs: [{}]",
                candidates.join(", ")
            ));
        }
        result
    }
}

impl Selected<'_, EdgeTypeSchema> {
    pub(crate) fn single_target(&self, source: &str) -> bool {
        self.pairs.iter().any(|p| p.source == source && p.single)
    }

    pub(crate) fn endpoint_errors(
        &self,
        source: &str,
        target: &str,
    ) -> Vec<(&'static str, String)> {
        if self.pairs.is_empty() {
            return self.definition.endpoint_errors(source, target);
        }
        if self
            .pairs
            .iter()
            .any(|p| p.source == source && p.target == target)
        {
            return Vec::new();
        }
        vec![(
            "endpoint_pair",
            format!(
                "Edge type '{}' does not allow directed pair {source} → {target}",
                self.definition.name
            ),
        )]
    }
}

fn compile_pairs(schema: &SchemaDefinition, label: &str) -> Result<Vec<IdField>> {
    let mut pairs = Vec::new();
    let mut legacy = false;
    for (source, object) in &schema.object_types {
        for (field, property) in &object.properties {
            let Some(rel) = property
                .relationship
                .as_ref()
                .filter(|r| r.edge_type == label)
            else {
                continue;
            };
            let Some(inverse) = &rel.inverse_label else {
                legacy = true;
                continue;
            };
            let target = rel
                .target_type
                .as_ref()
                .context("ID field requires target type")?;
            anyhow::ensure!(
                schema.object_types.contains_key(target),
                "{label}: unknown target type {target}"
            );
            anyhow::ensure!(
                !pairs.iter().any(|p: &IdField| p.source == *source),
                "{label}: duplicate ID field on {source}"
            );
            anyhow::ensure!(
                field != "name"
                    && !inverse.trim().is_empty()
                    && property.property_type == super::PropertyType::String
                    && !object.required_properties.contains(field)
                    && matches!(
                        rel.cardinality,
                        super::Cardinality::ManyToOne | super::Cardinality::ManyToMany
                    ),
                "{source}.{field}: invalid ID field"
            );
            if let Some(key) = &rel.evidence_field {
                anyhow::ensure!(
                    key != "name"
                        && !object.required_properties.contains(key)
                        && object
                            .properties
                            .get(key)
                            .is_some_and(|p| p.property_type == super::PropertyType::String
                                && p.relationship.is_none())
                        && object
                            .properties
                            .values()
                            .filter_map(|p| p.relationship.as_ref())
                            .filter(|r| r.evidence_field.as_ref() == Some(key))
                            .count()
                            == 1,
                    "{source}.{field}: evidenceField must name a separate optional string used by no other ID field"
                );
            }
            pairs.push(IdField {
                evidence: rel.evidence_field.clone(),
                source: source.clone(),
                field: field.clone(),
                target: target.clone(),
                inverse: inverse.clone(),
                single: rel.cardinality == super::Cardinality::ManyToOne,
            });
        }
    }
    anyhow::ensure!(
        !legacy || pairs.is_empty(),
        "{label}: cannot mix legacy and ID fields"
    );
    pairs.sort_by(|a, b| a.source.cmp(&b.source));
    Ok(pairs)
}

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
        let mut objects = HashMap::new();
        let mut edges = HashMap::new();
        let mut pairs = HashMap::new();
        for (label, object) in &schema.object_types {
            let validator = compile(&object.properties, &object.required_properties)
                .with_context(|| format!("Invalid object {}/{label}", schema.name))?;
            objects.insert(label.clone(), validator);
        }
        for (label, edge) in &schema.edge_types {
            let validator = compile(&edge.properties, &[])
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
    pub(super) fn new(definitions: Vec<SchemaDefinition>) -> Result<Self> {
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

    pub fn id_fields<'a>(
        &'a self,
        source: &'a str,
        binding: Option<&str>,
    ) -> impl Iterator<Item = (&'a str, &'a IdField)> {
        let namespace = self.object(source, binding).map(|s| s.schema.name.as_str());
        self.edge_names().filter_map(move |label| {
            let edge = self.edge(label)?;
            if Some(edge.schema.name.as_str()) != namespace {
                return None;
            }
            Some((label, edge.pairs.iter().find(|p| p.source == source)?))
        })
    }

    pub(crate) fn check_cardinality<'a>(
        &self,
        edge: &crate::Edge,
        source: &str,
        peers: impl Iterator<Item = &'a crate::Edge>,
    ) -> Result<()> {
        let label = edge.edge_type.as_str();
        if self.edge(label).is_some_and(|s| s.single_target(source)) {
            for other in peers {
                anyhow::ensure!(
                    other.from != edge.from
                        || other.edge_type != edge.edge_type
                        || other.to == edge.to,
                    "{label}: only one target allowed for {} ({} and {})",
                    edge.from,
                    edge.to,
                    other.to
                );
            }
        }
        Ok(())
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
