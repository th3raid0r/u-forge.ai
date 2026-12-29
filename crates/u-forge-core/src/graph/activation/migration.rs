//! Portable release planning over the same snapshots and writer as loose imports.
mod plan;

use super::{CancellationToken, EffectiveOntology, Facts, KnowledgeGraph, SchemaPreview};
use crate::schema::package::{Identity, Release, load_chain};
use crate::{EdgeKey, ObjectId, SchemaDefinition};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

const NAMESPACE: &str = "imported_schemas";
const MARKER: &str = "u-forge.package.identity";

/// In-process approval handle. Only the review data is serializable.
pub struct MigrationPreview {
    directory: PathBuf,
    activation: SchemaPreview,
    proposed: Facts,
    report: MigrationReport,
}

impl MigrationPreview {
    pub fn report(&self) -> &MigrationReport {
        &self.report
    }

    /// Resolve the owner against the same facts that were reviewed.
    pub fn node_name(&self, id: ObjectId) -> Option<&str> {
        self.activation
            .facts
            .nodes
            .get(&id)
            .map(|node| node.name.as_str())
    }

    /// Compare the final proposal with the captured facts, not intermediate steps.
    pub fn changes_facts(&self) -> bool {
        self.proposed != self.activation.facts
    }
}

#[derive(Debug, Serialize, PartialEq)]
pub struct MigrationReport {
    pub installed: Option<Identity>,
    pub adopt: Option<Identity>,
    pub target: Identity,
    /// Empty for an exact, already-installed release.
    pub steps: Vec<Step>,
}

impl MigrationReport {
    pub fn summary(&self) -> String {
        let action = match (&self.installed, &self.adopt) {
            _ if self.steps.is_empty() => "Already installed",
            (_, Some(_)) => "Adopt legacy",
            (Some(_), _) => "Upgrade",
            _ => "Install",
        };
        let mut lines = vec![format!(
            "{action} {} → v{}: {} step(s)",
            self.target.ontology,
            self.target.version,
            self.steps.len()
        )];
        for step in &self.steps {
            let repairs = step.nodes.iter().filter(|n| n.before != n.after).count();
            lines.push(format!(
                "v{}: objects {:?}, relationships {:?}; {} affected nodes ({repairs} repairs), {} affected edges, {} conflicts",
                step.release.version, step.objects, step.relationships,
                step.nodes.len(), step.edges.len(), step.conflicts.len()
            ));
            for change in &step.fields {
                let mut detail = format!("  {}.{}: {}", change.object, change.field, change.action);
                if let Some(from) = &change.renamed_from {
                    detail.push_str(&format!(" from {from}"));
                }
                if change.required {
                    detail.push_str(" (required)");
                }
                if let Some(value) = &change.default_if_absent {
                    detail.push_str(&format!("; if absent set {value}"));
                }
                for (name, delta) in &change.constraints {
                    detail.push_str(&format!("; {name} {delta}"));
                }
                lines.push(detail);
            }
            for (label, changes) in &step.endpoints {
                for (name, delta) in changes {
                    lines.push(format!("  {label}: {name} {delta}"));
                }
            }
            for conflict in &step.conflicts {
                lines.push(format!("  Blocked: {conflict}"));
            }
        }
        lines.join("\n")
    }
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Step {
    pub release: Identity,
    pub objects: Vec<String>,
    pub relationships: Vec<String>,
    pub fields: Vec<FieldChange>,
    pub endpoints: BTreeMap<String, BTreeMap<String, RuleDelta>>,
    pub nodes: Vec<NodeChange>,
    pub edges: Vec<EdgeKey>,
    pub conflicts: Vec<Conflict>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct FieldChange {
    pub object: String,
    pub field: String,
    pub action: &'static str,
    pub required: bool,
    pub renamed_from: Option<String>,
    pub default_if_absent: Option<Value>,
    pub constraints: BTreeMap<String, RuleDelta>,
}

/// Only changed constraints are included; null means the constraint is absent.
#[derive(Debug, Serialize, PartialEq)]
pub struct RuleDelta {
    pub before: Value,
    pub after: Value,
}

impl std::fmt::Display for RuleDelta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} → {}", self.before, self.after)
    }
}

#[derive(Debug, Serialize, PartialEq)]
pub struct NodeChange {
    pub id: ObjectId,
    pub object: String,
    pub before: Value,
    pub after: Value,
    pub defaults: Vec<String>,
    pub preserved: Vec<String>,
    pub renames: Vec<(String, String)>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Conflict {
    pub label: String,
    pub field: Option<String>,
    pub node: Option<ObjectId>,
    pub edge: Option<EdgeKey>,
    pub reason: String,
}

impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.label)?;
        if let Some(field) = &self.field {
            write!(f, ".{field}")?;
        }
        if let Some(node) = self.node {
            write!(f, " [{node}]")?;
        }
        if let Some(edge) = &self.edge {
            write!(f, " [{} → {}]", edge.from, edge.to)?;
        }
        write!(f, ": {}", self.reason)
    }
}

fn marked(release: &Release) -> Result<SchemaDefinition> {
    let mut definition = release.definition().clone();
    definition
        .metadata
        .insert(MARKER.into(), serde_json::to_string(release.identity())?);
    Ok(definition)
}

fn chain(directory: &Path, target: &Identity) -> Result<Vec<Release>> {
    let releases = load_chain(directory, &target.ontology, target.version)?;
    ensure!(
        releases.last().map(Release::identity) == Some(target),
        "Package changed; preview the exact target again"
    );
    Ok(releases)
}

fn marker(schema: &SchemaDefinition) -> Result<Option<Identity>> {
    schema
        .metadata
        .get(MARKER)
        .map(|s| serde_json::from_str(s))
        .transpose()
        .context("Invalid installed package identity")
}

pub(crate) fn verify(schema: &SchemaDefinition, release: &Release) -> Result<()> {
    let mut expected = marked(release)?;
    // Compilation generates these bookkeeping values anew on every load.
    expected.id = schema.id;
    expected.created_at = schema.created_at;
    expected.updated_at = schema.updated_at;
    ensure!(
        &expected == schema,
        "Installed definition differs from package; investigate before migrating"
    );
    Ok(())
}

impl KnowledgeGraph {
    /// Resolve the active marker against trusted portable sources, including after reopen.
    pub fn installed_package(&self, directory: &Path) -> Result<Option<Identity>> {
        Ok(self
            .installed_release(directory)?
            .map(|r| r.identity().clone()))
    }

    /// Return the same verified release for callers that also need its assets.
    pub fn installed_release(&self, directory: &Path) -> Result<Option<Release>> {
        self.installed_release_from(|_| Ok(directory.into()))
    }

    /// For content-addressed hosts. The marker is unverified at lookup time;
    /// never treat its strings as trusted paths. Verification follows resolution.
    pub fn installed_release_from(
        &self,
        resolve: impl FnOnce(&Identity) -> Result<PathBuf>,
    ) -> Result<Option<Release>> {
        let view = self.ontology();
        super::check_ontology(&self.storage.conn.lock(), &view)?;
        let Some(schema) = view.schema(NAMESPACE) else {
            return Ok(None);
        };
        let Some(id) = marker(&schema)? else {
            return Ok(None);
        };
        let release = chain(&resolve(&id)?, &id)?
            .pop()
            .context("Empty package chain")?;
        verify(&schema, &release)?;
        Ok(Some(release))
    }

    /// Pass `adopt` only to explicitly pin an equivalent loose legacy namespace.
    pub fn preview_migration(
        &self,
        directory: &Path,
        target: &Identity,
        adopt: Option<&Identity>,
    ) -> Result<MigrationPreview> {
        let releases = chain(directory, target)?;
        let before = self.ontology();
        let facts = self.activation_facts(&before)?;
        let schema = before.schema(NAMESPACE);
        let installed = schema.as_deref().map(marker).transpose()?.flatten();
        let start = match (schema, &installed, adopt) {
            (None, None, None) => releases.len() - 1,
            (Some(schema), None, Some(root)) => {
                ensure!(
                    root == releases[0].identity() && releases[0].matches_legacy(&schema),
                    "Legacy baseline mismatch"
                );
                0
            }
            (Some(schema), Some(id), None) => {
                let index = releases.iter().position(|r| r.identity() == id).context(
                    "Installed identity is not an ancestor; downgrade or divergent package",
                )?;
                verify(&schema, &releases[index])?;
                index + 1
            }
            _ => anyhow::bail!(
                "Legacy adoption requires an unmarked imported namespace and explicit root identity"
            ),
        };
        let mut report = MigrationReport {
            installed,
            adopt: adopt.cloned(),
            target: target.clone(),
            steps: Vec::new(),
        };
        let mut proposed = facts.clone();
        let mut after = before.clone();
        for release in &releases[start..] {
            let next = Arc::new(after.replacing(NAMESPACE, Some(Arc::new(marked(release)?)))?);
            let step = self.plan_step(&after, &next, release, &mut proposed)?;
            let blocked = !step.conflicts.is_empty();
            report.steps.push(step);
            after = next;
            if blocked {
                break;
            }
        }
        for node in proposed.nodes.values_mut() {
            if node.properties != facts.nodes[&node.id].properties {
                node.touch();
            }
        }
        let conflicts = report
            .steps
            .iter()
            .flat_map(|s| &s.conflicts)
            .map(ToString::to_string)
            .collect();
        Ok(MigrationPreview {
            directory: directory.into(),
            report,
            proposed,
            activation: SchemaPreview {
                before,
                after,
                facts,
                changes: vec![],
                conflicts,
            },
        })
    }

    /// Explicit approval only. Re-load the pinned lineage; never execute a changed file.
    pub fn apply_migration(
        &self,
        preview: &MigrationPreview,
        token: &CancellationToken,
    ) -> Result<()> {
        token.check_cancelled()?;
        chain(&preview.directory, &preview.report.target)?;
        self.commit_activation(&preview.activation, Some(&preview.proposed), None, token)
    }
}
