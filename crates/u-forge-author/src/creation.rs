//! Prepare an original v1 in memory. Only the host supplies the destination.
use crate::{Candidate, Issue, Release, Workspace, WorkspaceBinding};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io, path::PathBuf};

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ValidateWorld {
    /// New ID: 1–80 lowercase ASCII letters, digits or hyphens.
    ontology: String,
    /// Map each type label to {name: "add_<label>", properties: {...}}.
    /// Define links on source properties with relationship: {edgeType, targetType}.
    definitions: BTreeMap<String, Value>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateWorld {
    /// Exact package.sha256 returned by validate_world on this connection.
    sha256: String,
}

pub struct Creation {
    root: PathBuf,
    validated: Option<Box<Release>>,
}

impl Creation {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            validated: None,
        }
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
        let world = Workspace::install(&self.root, vec![*release]).map_err(|error| {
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
            root: self.root.clone(),
            world: world.world,
        };
        Ok((binding, result))
    }
}
