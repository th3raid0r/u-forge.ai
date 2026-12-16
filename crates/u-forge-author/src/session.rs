//! One host-selected scratch binding, optionally granted schema authoring.
use crate::{Issue, WorkspaceBinding};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use u_forge_core::schema::package::{Candidate, Release};
use uuid::Uuid;

pub struct Session {
    binding: WorkspaceBinding,
    output: Option<PathBuf>,
    draft: Option<Draft>,
}

struct Draft {
    id: Uuid,
    revision: String,
    base: Release,
    candidate: Candidate,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Start {
    pub expected_revision: String,
    pub version: u32,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DraftId {
    pub draft: Uuid,
}

#[derive(Deserialize)]
#[serde(
    tag = "operation",
    content = "arguments",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum SchemaOperation {
    StartDraft(Start),
    InspectDraft(DraftId),
    DiscardDraft(DraftId),
}

impl Session {
    /// Host configuration only. None grants ordinary fact operations only.
    pub fn launch(binding: WorkspaceBinding, output: Option<PathBuf>) -> anyhow::Result<Self> {
        let output = output.map(|path| path.canonicalize()).transpose()?;
        if let Some(path) = &output {
            anyhow::ensure!(
                path.is_dir() && !path.starts_with(binding.root.canonicalize()?),
                "Select an existing export directory outside the scratch world"
            );
        }
        Ok(Self {
            binding,
            output,
            draft: None,
        })
    }

    fn draft(&mut self, id: Uuid) -> Result<&mut Draft, Issue> {
        self.draft
            .as_mut()
            .filter(|d| d.id == id)
            .ok_or_else(|| Issue::new("stale_draft", "No matching draft revision"))
    }

    pub fn execute(&mut self, operation: SchemaOperation) -> Result<Value, Issue> {
        use SchemaOperation::*;
        self.output
            .as_ref()
            .ok_or_else(|| Issue::new("denied", "Schema authoring disabled at launch"))?;
        let world = self.binding.reopen()?;
        match operation {
            StartDraft(request) => {
                if self.draft.is_some() {
                    return Err(Issue::new(
                        "draft_exists",
                        "Discard the current draft first",
                    ));
                }
                let revision = world.status()?.revision;
                if request.expected_revision != revision {
                    return Err(Issue::new(
                        "stale_revision",
                        "Rediscover the active release",
                    ));
                }
                let candidate = world.release.successor()?;
                if candidate.version != request.version {
                    return Err(Issue::new(
                        "invalid_version",
                        format!("Expected version {}", candidate.version),
                    ));
                }
                let id = Uuid::new_v4();
                let reply = json!({"draft": id, "base": world.release.identity(), "version": candidate.version});
                self.draft = Some(Draft {
                    id,
                    revision,
                    base: world.release,
                    candidate,
                });
                Ok(reply)
            }
            InspectDraft(request) => {
                let draft = self.draft(request.draft)?;
                Ok(
                    json!({"draft":draft.id,"current":draft.revision == world.status()?.revision,"base":draft.base.identity(), "before":draft.base.source(), "after":draft.candidate}),
                )
            }
            DiscardDraft(request) => {
                self.draft(request.draft)?;
                self.draft = None;
                Ok(json!({"discarded":request.draft}))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Initialize, Workspace};

    #[test]
    fn direct_operations_require_launch_grant_and_matching_draft() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("scratch");
        let world = Workspace::initialize(
            &root,
            Initialize::Legacy {
                directory: "tests/fixtures/harbor".into(),
                ontology: "harbor".into(),
            },
        )?;
        let revision = world.status()?.revision;
        let start = || {
            SchemaOperation::StartDraft(Start {
                expected_revision: revision.clone(),
                version: 2,
            })
        };
        let binding = WorkspaceBinding::bind(root.clone())?;
        let mut disabled = Session::launch(binding.clone(), None)?;
        assert_eq!(disabled.execute(start()).unwrap_err().code, "denied");
        assert!(Session::launch(binding.clone(), Some(root.join("packages"))).is_err());
        let mut session = Session::launch(binding, Some(tmp.path().into()))?;
        let result = session.execute(start())?;
        let draft = serde_json::from_value(result["draft"].clone())?;
        assert_eq!(session.execute(start()).unwrap_err().code, "draft_exists");
        let inspect = || SchemaOperation::InspectDraft(DraftId { draft });
        assert_eq!(session.execute(inspect())?["after"]["version"], 2);
        session.execute(SchemaOperation::DiscardDraft(DraftId { draft }))?;
        assert_eq!(session.execute(inspect()).unwrap_err().code, "stale_draft");
        assert_eq!(Workspace::open(&root)?.status()?.revision, revision);
        Ok(())
    }
}
