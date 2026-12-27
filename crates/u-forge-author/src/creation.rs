//! Prepare an original v1 in memory. Only the host supplies the destination.
use crate::{Candidate, Issue, Release, Workspace, WorkspaceBinding};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io, path::PathBuf};
use u_forge_core::StorageConfig;

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ValidateWorld {
    /// New ID: 1–80 lowercase ASCII letters, digits or hyphens.
    ontology: String,
    /// Map each type label to `{name: "add_<label>", properties: {...}}`.
    /// Define links on source properties with relationship: {edgeType, targetType}.
    definitions: BTreeMap<String, Value>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateWorld {
    /// Exact package.sha256 returned by validate_world on this connection.
    sha256: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportWorld {
    /// Optional check of the manifest file only, for older clients.
    sha256: Option<String>,
}

pub struct Creation {
    storage: StorageConfig,
    validated: Option<Box<Release>>,
}

impl Creation {
    pub fn new(root: PathBuf) -> Self {
        Self::configured(StorageConfig {
            db_path: root,
            ..Default::default()
        })
    }

    pub fn configured(storage: StorageConfig) -> Self {
        Self {
            storage,
            validated: None,
        }
    }

    pub fn import_world(
        &self,
        source: &std::path::Path,
        input: ImportWorld,
        cancel: &u_forge_core::queue::CancellationToken,
    ) -> Result<(WorkspaceBinding, Value), Issue> {
        let imported = u_forge_core::graph::handoff::import_world(
            source,
            input.sha256.as_deref(),
            &self.storage,
            cancel,
        )
        .map_err(|error| Issue::new("import_failed", format!("{error:#}")))?;
        let binding = WorkspaceBinding {
            storage: StorageConfig {
                db_path: imported.path,
                ..self.storage.clone()
            },
            world: imported.world_id.to_string(),
        };
        let revision = crate::revision(&binding.world, imported.revision_digest);
        let summary = imported.summary;
        let result = json!({
            "package": summary.package, "revision": revision,
            "node_count": summary.node_count, "edge_count": summary.edge_count
        });
        Ok((binding, result))
    }

    pub fn validate(&mut self, input: ValidateWorld) -> Result<Value, Issue> {
        self.validated = None;
        let mut candidate = Candidate::initial(input.ontology);
        candidate.definitions = input.definitions;
        let release = candidate
            .validate(None)
            .map_err(|e| Issue::new("invalid_ontology", format!("{e:#}")))?;
        let result = json!({"package": release.identity()});
        self.validated = Some(Box::new(release));
        Ok(result)
    }

    pub fn create(&mut self, input: CreateWorld) -> Result<(WorkspaceBinding, Value), Issue> {
        let release = self
            .validated
            .take_if(|r| r.identity().sha256 == input.sha256)
            .ok_or_else(|| {
                Issue::new(
                    "not_validated",
                    "Call validate_world and pass its package.sha256 on this connection",
                )
            })?;
        let world = Workspace::install(&self.storage, vec![*release]).map_err(|error| {
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::AlreadyExists)
            {
                Issue::new(
                    "destination_exists",
                    "Select a new scratch path; existing destinations cannot be replaced",
                )
            } else {
                Issue::from(error)
            }
        })?;
        let stats = world.graph.get_stats()?;
        let status = world.status()?;
        let result = json!({
            "package": status.package, "revision": status.revision,
            "node_count": stats.node_count, "edge_count": stats.edge_count
        });
        // Pin the ID we just wrote, not whatever a second open might find.
        let binding = WorkspaceBinding {
            storage: self.storage.clone(),
            world: world.world,
        };
        Ok((binding, result))
    }
}
