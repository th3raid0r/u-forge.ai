//! A preview retains values, not a transaction. Approval covers only those
//! definitions and facts; never validate a moving world or replay a repair.
use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Result, ensure};
use rusqlite::{Connection, TransactionBehavior, params};

use super::{KnowledgeGraphStorage as Storage, edit::check_ontology};
use crate::queue::CancellationToken;
use crate::{
    Edge, EdgeKey, EffectiveOntology, GraphChange, KnowledgeGraph, ObjectId, ObjectMetadata,
    SchemaDefinition,
};

#[cfg(test)]
mod tests;

#[derive(PartialEq)]
struct Facts {
    nodes: HashMap<ObjectId, ObjectMetadata>,
    edges: HashMap<EdgeKey, Edge>,
}

impl Facts {
    fn read(conn: &Connection) -> Result<Self> {
        Ok(Self {
            nodes: Storage::get_all_objects_on(conn)?
                .into_iter()
                .map(|n| (n.id, n))
                .collect(),
            edges: Storage::get_all_edges_on(conn)?
                .into_iter()
                .map(|e| (EdgeKey::from(&e), e))
                .collect(),
        })
    }
}

/// A one-step return route, not a backup. Re-preview against current lore.
pub struct PreviousSchemas {
    before: Arc<EffectiveOntology>,
    after: Arc<EffectiveOntology>,
}

pub struct SchemaPreview {
    before: Arc<EffectiveOntology>,
    after: Arc<EffectiveOntology>,
    facts: Facts,
    changes: Vec<String>,
    conflicts: Vec<String>,
}

impl SchemaPreview {
    pub fn changes(&self) -> &[String] {
        &self.changes
    }
    pub fn conflicts(&self) -> &[String] {
        &self.conflicts
    }
    pub fn is_bootstrap(&self) -> bool {
        self.facts.nodes.is_empty()
            && self.facts.edges.is_empty()
            && self.before.definitions().all(|s| s.name == "default")
    }

    pub fn has_imported_schemas(&self) -> bool {
        self.after.definitions().any(|s| s.name != "default")
    }

    fn describe(&mut self) {
        for schema in self.before.definitions() {
            if self.after.schema(&schema.name).is_none() {
                self.changes
                    .push(format!("Remove namespace {}", schema.name));
            }
        }
        for schema in self.after.definitions() {
            let old = self.before.schema(&schema.name);
            if old.as_deref() != Some(schema) {
                let action = if old.is_some() { "Replace" } else { "Add" };
                self.changes.push(format!(
                    "{action} {}: {} object types, {} relationship types",
                    schema.name,
                    schema.object_types.len(),
                    schema.edge_types.len()
                ));
            }
        }
        for name in self.after.object_names() {
            let sources: Vec<_> = self
                .after
                .object_variants(name)
                .map(|s| s.schema.name.as_str())
                .collect();
            if sources.len() > 1 {
                self.changes.push(format!(
                    "Object collision {name}: {}. Unbound uses {}; explicit bindings stay exact.",
                    sources.join(", "),
                    sources[0]
                ));
            }
        }
        for name in self.after.edge_names() {
            let mut sources: Vec<_> = self
                .after
                .definitions()
                .filter(|s| s.edge_types.contains_key(name))
                .map(|s| s.name.as_str())
                .collect();
            if sources.len() > 1 {
                sources.sort();
                self.changes.push(format!(
                    "Relationship collision {name}: {}. Uses {}.",
                    sources.join(", "),
                    self.after.edge(name).unwrap().schema.name
                ));
            }
        }
        // Even compatible facts can switch definitions via fallback.
        for node in self.facts.nodes.values() {
            let binding = node.schema_name.as_deref();
            for (label, field) in self.after.id_fields(&node.object_type, binding) {
                let text = node.properties.get(&field.field).and_then(|v| v.as_str());
                let targets = self
                    .facts
                    .edges
                    .values()
                    .filter(|e| e.from == node.id && e.edge_type.as_str() == label)
                    .filter_map(|e| self.facts.nodes.get(&e.to))
                    .map(|n| (n.id, n.name.as_str()))
                    .collect::<Vec<_>>();
                let candidates = self
                    .facts
                    .nodes
                    .values()
                    .filter(|n| n.object_type == field.target && Some(n.name.as_str()) == text)
                    .map(|n| n.id);
                self.changes.push(format!(
                    "{} [{}] {label}: {}",
                    node.name,
                    node.id,
                    field.review(text, &targets, candidates)
                ));
            }
            let old = self
                .before
                .object(&node.object_type, binding)
                .map(|s| (s.schema.name.as_str(), s.definition));
            let new = self
                .after
                .object(&node.object_type, binding)
                .map(|s| (s.schema.name.as_str(), s.definition));
            if old != new {
                self.changes.push(format!(
                    "{} [{}] ({}): rules changed ({} → {})",
                    node.name,
                    node.id,
                    node.object_type,
                    old.map_or("no rules", |s| s.0),
                    new.map_or("no rules", |s| s.0)
                ));
            }
        }
        for edge in self.facts.edges.values() {
            let label = edge.edge_type.as_str();
            let old = self
                .before
                .edge(label)
                .map(|s| (&s.schema.name, s.definition));
            let new = self
                .after
                .edge(label)
                .map(|s| (&s.schema.name, s.definition));
            if old != new {
                self.changes.push(format!(
                    "{} —{label}→ {}: relationship rules changed",
                    edge.from, edge.to
                ));
            }
        }
        self.changes.sort();
        self.changes.push(format!(
            "Checked {} objects and {} relationships. No lore will be changed.",
            self.facts.nodes.len(),
            self.facts.edges.len()
        ));
    }
}

impl KnowledgeGraph {
    /// Directory imports supersede the built-in placeholder, not other namespaces.
    pub fn preview_imported_schemas(&self, schema: SchemaDefinition) -> Result<SchemaPreview> {
        ensure!(
            schema.name == "imported_schemas",
            "Expected imported_schemas namespace"
        );
        let before = self.ontology();
        let after = before
            .replacing("default", None)?
            .replacing("imported_schemas", Some(Arc::new(schema)))?;
        self.preview_schemas(before, Arc::new(after))
    }

    pub fn preview_clear_schemas(&self) -> Result<SchemaPreview> {
        self.preview_schemas(self.ontology(), Arc::default())
    }

    pub fn preview_previous_schemas(&self, previous: &PreviousSchemas) -> Result<SchemaPreview> {
        self.preview_schemas(previous.after.clone(), previous.before.clone())
    }

    fn preview_schemas(
        &self,
        before: Arc<EffectiveOntology>,
        after: Arc<EffectiveOntology>,
    ) -> Result<SchemaPreview> {
        let facts = {
            let mut conn = self.storage.conn.lock();
            let tx = conn.transaction()?;
            check_ontology(&tx, &before)?;
            let facts = Facts::read(&tx)?;
            tx.commit()?;
            facts
        };
        let mut conflicts = Vec::new();
        for node in facts.nodes.values() {
            if let Err(error) = self.schema_manager.validate_object_strict(&after, node) {
                conflicts.push(format!(
                    "{} [{}] {}/{}: {error:#}",
                    node.name,
                    node.id,
                    node.schema_name.as_deref().unwrap_or("unbound"),
                    node.object_type
                ));
            }
        }
        for edge in facts.edges.values() {
            let source = facts
                .nodes
                .get(&edge.from)
                .ok_or(crate::EditError::MissingEndpoint(edge.from))?;
            let target = facts
                .nodes
                .get(&edge.to)
                .ok_or(crate::EditError::MissingEndpoint(edge.to))?;
            if let Err(error) = self
                .schema_manager
                .validate_edge_strict(&after, edge, source, target)
                .and_then(|()| {
                    after.check_cardinality(edge, &source.object_type, facts.edges.values())
                })
            {
                conflicts.push(format!(
                    "{} [{}] ({}) —{}→ {} [{}] ({}): {error:#}",
                    source.name,
                    source.id,
                    source.object_type,
                    edge.edge_type,
                    target.name,
                    target.id,
                    target.object_type
                ));
            }
        }
        conflicts.sort();
        let mut preview = SchemaPreview {
            before,
            after,
            facts,
            changes: Vec::new(),
            conflicts,
        };
        preview.describe();
        Ok(preview)
    }

    /// Explicit approval. Recheck under SQLite's writer reservation, including
    /// writes made through other handles while the preview was visible.
    pub fn activate_schemas(
        &self,
        preview: &SchemaPreview,
        token: &CancellationToken,
    ) -> Result<PreviousSchemas> {
        if let Some(first) = preview.conflicts.first() {
            anyhow::bail!(
                "Incompatible schemas: {first}. Correct the definition or facts manually and preview again."
            );
        }
        token.check_cancelled()?;
        let mut active = self.schema_manager.ontology.write();
        ensure!(
            Arc::ptr_eq(&active, &preview.before),
            "Schemas changed; preview again"
        );
        let mut conn = self.storage.conn.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_ontology(&tx, &preview.before)?;
        ensure!(
            Facts::read(&tx)? == preview.facts,
            "World changed; preview again"
        );
        for schema in preview.before.definitions() {
            if preview.after.schema(&schema.name).is_none() {
                tx.execute("DELETE FROM schemas WHERE name = ?1", [&schema.name])?;
            }
        }
        for schema in preview.after.definitions() {
            if preview.before.schema(&schema.name).as_deref() != Some(schema) {
                tx.execute(
                    "INSERT INTO schemas(name, definition) VALUES (?1, ?2)
                     ON CONFLICT(name) DO UPDATE SET definition=excluded.definition",
                    params![schema.name, serde_json::to_string(schema)?],
                )?;
            }
        }
        check_ontology(&tx, &preview.after)?;
        let _permit = token.publication_permit()?;
        tx.commit()?;
        *active = preview.after.clone();
        drop(active);
        self.emit_change(if preview.after.is_empty() {
            GraphChange::SchemasCleared
        } else {
            GraphChange::SchemasActivated
        });
        Ok(PreviousSchemas {
            before: preview.before.clone(),
            after: preview.after.clone(),
        })
    }
}
