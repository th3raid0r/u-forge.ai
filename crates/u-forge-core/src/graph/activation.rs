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

pub mod migration;
#[cfg(test)]
mod tests;

#[derive(Clone, PartialEq)]
struct Facts {
    nodes: HashMap<ObjectId, ObjectMetadata>,
    edges: HashMap<EdgeKey, Edge>,
}

// The existing bundled starter keeps its empty-graph behavior. A handoff
// represents a different campaign and must not inherit earlier write receipts.
enum WorldSeed<'a> {
    Bundled(&'a super::handoff::Snapshot),
    SelectedHandoff(&'a super::handoff::Snapshot),
}

impl WorldSeed<'_> {
    fn snapshot(&self) -> &super::handoff::Snapshot {
        match self {
            Self::Bundled(snapshot) | Self::SelectedHandoff(snapshot) => snapshot,
        }
    }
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

impl Storage {
    /// Low-level schema registration historically allows unrelated legacy
    /// violations. It must not strand an embedded identity or introduce
    /// ambiguous keys, even when a second connection is editing this world.
    pub(crate) fn publish_schema(
        &self,
        before: &EffectiveOntology,
        after: &EffectiveOntology,
        name: &str,
    ) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_ontology(&tx, before)?;
        if before.definitions().chain(after.definitions()).any(|s| {
            s.object_types.values().any(|o| !o.anchors.is_empty())
                || s.edge_types.values().any(|e| e.rule.is_some())
        }) {
            let facts = Facts::read(&tx)?;
            for node in facts.nodes.values() {
                if let Some(selected) = after.object(&node.object_type, node.schema_name.as_deref())
                    && !selected.definition.anchors.is_empty()
                {
                    let properties = node
                        .properties
                        .as_object()
                        .ok_or_else(|| anyhow::anyhow!("Invalid owner properties"))?;
                    let result = selected.normalize(
                        properties,
                        crate::schema::validation::NormalizationPolicy::STRICT,
                    );
                    ensure!(
                        result.errors.is_empty(),
                        "Invalid anchor owner {}: {:?}",
                        node.id,
                        result.errors
                    );
                }
            }
            for edge in facts.edges.values() {
                let rich = |view: &EffectiveOntology| {
                    view.edge(edge.edge_type.as_str())
                        .is_some_and(|e| e.definition.rule.is_some())
                };
                if !edge.is_anchored() && !rich(before) && !rich(after) {
                    continue;
                }
                let source = facts
                    .nodes
                    .get(&edge.from)
                    .ok_or(crate::EditError::MissingEndpoint(edge.from))?;
                let target = facts
                    .nodes
                    .get(&edge.to)
                    .ok_or(crate::EditError::MissingEndpoint(edge.to))?;
                after.check_anchor_transition(before, edge, source, target)?;
                if rich(before) || rich(after) {
                    // Empty worlds permit untyped writes, but deleting the last
                    // schema must not silently drop a retained fact's contract.
                    ensure!(
                        !after.is_empty(),
                        "Cannot remove schema for retained {}",
                        edge.edge_type.as_str()
                    );
                    crate::SchemaManager::check_edge(
                        after,
                        edge,
                        source,
                        target,
                        crate::schema::AnchorCheck::Retained,
                    )?;
                    after.check_cardinality(edge, &source.object_type, facts.edges.values())?;
                } else {
                    after.check_anchor_endpoints(
                        edge,
                        source,
                        target,
                        crate::schema::AnchorCheck::Retained,
                    )?;
                }
            }
        }
        if let Some(schema) = after.schema(name) {
            tx.execute(
                "INSERT OR REPLACE INTO schemas(name, definition) VALUES (?1, ?2)",
                params![name, serde_json::to_string(&schema)?],
            )?;
        } else {
            tx.execute("DELETE FROM schemas WHERE name = ?1", [name])?;
        }
        tx.commit()?;
        Ok(())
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
        let mut paired = false;
        for name in self.after.edge_names() {
            let selected = self.after.edge(name).unwrap();
            if let Some(rule) = &selected.definition.rule {
                let mut fields = selected
                    .definition
                    .properties
                    .iter()
                    .map(|(key, property)| {
                        let required = if property.validation.as_ref().is_some_and(|v| v.required) {
                            " required"
                        } else {
                            ""
                        };
                        format!("{key}: {}{required}", property.property_type.name())
                    })
                    .collect::<Vec<_>>();
                fields.sort();
                let visibility = match rule.visibility {
                    Some(crate::schema::Visibility::Public) => "public",
                    Some(crate::schema::Visibility::Private) => "private",
                    None => "unmarked",
                };
                self.changes.push(format!(
                    "Relationship {name} ({:?}, {visibility}): {}; fields [{}]",
                    rule.cardinality,
                    rule.display_pairs(),
                    fields.join(", ")
                ));
            }
            for pair in selected.pairs {
                paired = true;
                self.changes.push(format!(
                    "ID field {}.{} —{name}→ {} ({}; inverse: {})",
                    pair.source,
                    pair.field,
                    pair.target,
                    if pair.single { "one" } else { "many" },
                    pair.inverse
                ));
            }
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
        // Index literal evidence once per preview. This is not import lookup.
        let mut names = HashMap::new();
        let mut outgoing = HashMap::new();
        if paired {
            for node in self.facts.nodes.values() {
                names
                    .entry((node.object_type.as_str(), node.name.as_str()))
                    .or_insert_with(Vec::new)
                    .push(node.id);
            }
            for edge in self.facts.edges.values() {
                if let Some(to) = self.facts.nodes.get(&edge.to) {
                    outgoing
                        .entry((edge.from, edge.edge_type.as_str()))
                        .or_insert_with(Vec::new)
                        .push((to.id, to.name.as_str()));
                }
            }
        }
        // Even compatible facts can switch definitions via fallback.
        for node in self.facts.nodes.values() {
            let binding = node.schema_name.as_deref();
            for (label, field) in self.after.id_fields(&node.object_type, binding) {
                let text = node.properties.get(&field.field).and_then(|v| v.as_str());
                let targets = outgoing
                    .get(&(node.id, label))
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let candidates = text
                    .and_then(|t| names.get(&(field.target.as_str(), t)))
                    .into_iter()
                    .flatten()
                    .copied();
                self.changes.push(format!(
                    "{} [{}] {label}: {}",
                    node.name,
                    node.id,
                    field.review(text, targets, candidates)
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
        let facts = self.activation_facts(&before)?;
        let mut conflicts = Vec::new();
        let mut edges = Vec::new();
        self.check_activation(
            &before,
            &after,
            &facts,
            |_, message| conflicts.push(message),
            |_, message| edges.push(message),
        )?;
        conflicts.extend(edges);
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

    fn activation_facts(&self, before: &EffectiveOntology) -> Result<Facts> {
        let mut conn = self.storage.conn.lock();
        let tx = conn.transaction()?;
        check_ontology(&tx, before)?;
        let facts = Facts::read(&tx)?;
        tx.commit()?;
        Ok(facts)
    }

    fn check_activation(
        &self,
        before: &EffectiveOntology,
        after: &EffectiveOntology,
        facts: &Facts,
        mut on_node: impl FnMut(&ObjectMetadata, String),
        mut on_edge: impl FnMut(&Edge, String),
    ) -> Result<()> {
        for node in facts.nodes.values() {
            if let Err(error) = self.schema_manager.validate_object_strict(after, node) {
                on_node(
                    node,
                    format!(
                        "{} [{}] {}/{}: {error:#}",
                        node.name,
                        node.id,
                        node.schema_name.as_deref().unwrap_or("unbound"),
                        node.object_type
                    ),
                );
            }
        }
        let mut groups = HashMap::new();
        for edge in facts.edges.values() {
            if after
                .edge(edge.edge_type.as_str())
                .is_some_and(|s| !s.pairs.is_empty() || s.definition.rule.is_some())
            {
                groups
                    .entry((edge.from, edge.edge_type.as_str()))
                    .or_insert_with(Vec::new)
                    .push(edge);
            }
        }
        for group in groups.values_mut() {
            group.sort_by_key(|e| e.to.to_string());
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
                .validate_retained_edge(after, edge, source, target)
                .and_then(|()| after.check_anchor_transition(before, edge, source, target))
                .and_then(|()| {
                    let peers = groups
                        .get(&(edge.from, edge.edge_type.as_str()))
                        .into_iter()
                        .flatten()
                        .copied();
                    after.check_cardinality(edge, &source.object_type, peers)
                })
            {
                on_edge(
                    edge,
                    format!(
                        "{} [{}] ({}) —{}→ {} [{}] ({}): {error:#}",
                        source.name,
                        source.id,
                        source.object_type,
                        edge.edge_type,
                        target.name,
                        target.id,
                        target.object_type
                    ),
                );
            }
        }
        Ok(())
    }

    /// Explicit approval. Recheck under SQLite's writer reservation, including
    /// writes made through other handles while the preview was visible.
    pub fn activate_schemas(
        &self,
        preview: &SchemaPreview,
        token: &CancellationToken,
    ) -> Result<PreviousSchemas> {
        self.commit_activation(preview, None, None, token)?;
        Ok(PreviousSchemas {
            before: preview.before.clone(),
            after: preview.after.clone(),
        })
    }

    /// Desktop first run already has a graph handle. Publish the exact example
    /// and the chosen rules together, behind the normal bootstrap recheck.
    pub(crate) fn activate_bundled_world(
        &self,
        preview: &SchemaPreview,
        manifest: &std::path::Path,
        token: &CancellationToken,
    ) -> Result<(PreviousSchemas, super::handoff::Summary)> {
        ensure!(
            preview.is_bootstrap(),
            "A starter world requires an empty graph"
        );
        let selected = preview
            .after
            .schema("imported_schemas")
            .ok_or_else(|| anyhow::anyhow!("Missing starter ontology"))?;
        let (summary, seed) = super::handoff::starter(manifest, &selected, token)?;
        Ok((
            self.activate_world_snapshot(preview, WorldSeed::Bundled(&seed), token)?,
            summary,
        ))
    }

    /// Import a user-selected local handoff. Never merge into an existing world.
    pub(crate) fn activate_world_handoff(
        &self,
        manifest: &std::path::Path,
        token: &CancellationToken,
    ) -> Result<(PreviousSchemas, super::handoff::Summary)> {
        let (summary, seed, rules) = super::handoff::read_manifest(manifest, None, token)?;
        let preview = self.preview_imported_schemas(rules)?;
        ensure!(
            preview.is_bootstrap(),
            "Import World requires a fresh desktop profile"
        );
        Ok((
            self.activate_world_snapshot(&preview, WorldSeed::SelectedHandoff(&seed), token)?,
            summary,
        ))
    }

    fn activate_world_snapshot(
        &self,
        preview: &SchemaPreview,
        seed: WorldSeed<'_>,
        token: &CancellationToken,
    ) -> Result<PreviousSchemas> {
        seed.snapshot().validate(self, &preview.after, token)?;
        self.commit_activation(preview, None, Some(seed), token)?;
        Ok(PreviousSchemas {
            before: preview.before.clone(),
            after: preview.after.clone(),
        })
    }

    fn commit_activation(
        &self,
        preview: &SchemaPreview,
        proposed: Option<&Facts>,
        seed: Option<WorldSeed<'_>>,
        token: &CancellationToken,
    ) -> Result<()> {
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
        if matches!(seed, Some(WorldSeed::SelectedHandoff(_))) {
            ensure!(
                !tx.prepare("SELECT 1 FROM mutation_receipts LIMIT 1")?
                    .exists([])?,
                "This profile retains earlier world edits. Import into a fresh desktop profile instead."
            );
        }
        if Arc::ptr_eq(&preview.before, &preview.after) {
            return Ok(());
        }
        if let Some(facts) = proposed {
            let mut update =
                tx.prepare("UPDATE nodes SET properties=?2, updated_at=?3 WHERE id=?1")?;
            for node in facts.nodes.values() {
                if node != &preview.facts.nodes[&node.id] {
                    token.check_cancelled()?;
                    ensure!(
                        update.execute(params![
                            node.id.to_string(),
                            node.properties.to_string(),
                            node.updated_at.to_rfc3339()
                        ])? == 1,
                        "Migration write ignored for {}",
                        node.id
                    );
                }
            }
        }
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
        if let Some(seed) = seed {
            seed.snapshot().seed(&tx, token)?;
        }
        if let Some(expected) = proposed {
            ensure!(
                Facts::read(&tx)? == *expected,
                "Migration fact readback mismatch"
            );
        }
        let _permit = token.publication_permit()?;
        tx.commit()?;
        *active = preview.after.clone();
        drop(active);
        self.emit_change(if preview.after.is_empty() {
            GraphChange::SchemasCleared
        } else {
            GraphChange::SchemasActivated
        });
        Ok(())
    }
}
