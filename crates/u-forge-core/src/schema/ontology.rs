//! Immutable selection over one active set of schema definitions. No validation policy here.
use super::{EdgeTypeSchema, ObjectTypeSchema, SchemaDefinition};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// A label's definition and the namespace/revision that supplied it. The
/// reference is valid for this snapshot, even if a later save reuses the
/// same schema ID and version.
#[derive(Debug)]
pub struct Selected<'a, T> {
    pub schema: &'a SchemaDefinition,
    pub definition: &'a T,
}

/// Published by `SchemaManager` on open and when the active set changes.
/// The indexes share definitions; no property trees are copied on lookup.
#[derive(Debug, Default)]
pub struct EffectiveOntology {
    schemas: HashMap<String, Arc<SchemaDefinition>>,
    objects: BTreeMap<String, Vec<Arc<SchemaDefinition>>>,
    edges: BTreeMap<String, Arc<SchemaDefinition>>,
}

impl EffectiveOntology {
    pub(super) fn new(schemas: HashMap<String, Arc<SchemaDefinition>>) -> Self {
        let mut ordered: Vec<_> = schemas.values().collect();
        ordered.sort_by_key(|schema| match schema.name.as_str() {
            "imported_schemas" => (0, ""),
            "default" => (1, ""),
            name => (2, name),
        });
        let mut objects = BTreeMap::<_, Vec<_>>::new();
        let mut edges = BTreeMap::new();
        for schema in ordered {
            for label in schema.object_types.keys() {
                objects
                    .entry(label.clone())
                    .or_default()
                    .push(schema.clone());
            }
            for label in schema.edge_types.keys() {
                edges.entry(label.clone()).or_insert_with(|| schema.clone());
            }
        }
        Self {
            schemas,
            objects,
            edges,
        }
    }

    pub(super) fn replacing(&self, name: &str, replacement: Option<Arc<SchemaDefinition>>) -> Self {
        let mut schemas = self.schemas.clone();
        if let Some(schema) = replacement {
            schemas.insert(name.to_owned(), schema);
        } else {
            schemas.remove(name);
        }
        Self::new(schemas)
    }

    pub(super) fn schema(&self, name: &str) -> Option<Arc<SchemaDefinition>> {
        self.schemas.get(name).cloned()
    }

    /// IDs, versions and timestamps can all be reused on replacement. Compare
    /// the complete namespace set and definitions, independent of map order.
    pub(crate) fn matches_definitions(&self, definitions: &[SchemaDefinition]) -> bool {
        definitions.len() == self.schemas.len()
            && definitions
                .iter()
                .all(|schema| self.schemas.get(&schema.name).map(Arc::as_ref) == Some(schema))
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
            schema,
            definition: schema.object_types.get(label)?,
        })
    }

    /// Edges have no namespace binding, even between two bound nodes.
    pub fn edge(&self, label: &str) -> Option<Selected<'_, EdgeTypeSchema>> {
        let schema = self.edges.get(label)?;
        Some(Selected {
            schema,
            definition: &schema.edge_types[label],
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
                schema,
                definition: &schema.object_types[label],
            })
    }
}

impl From<SchemaDefinition> for EffectiveOntology {
    fn from(schema: SchemaDefinition) -> Self {
        Self::new(HashMap::from([(schema.name.clone(), Arc::new(schema))]))
    }
}
