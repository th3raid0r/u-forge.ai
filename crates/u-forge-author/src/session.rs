//! One host-selected scratch binding, optionally granted schema authoring.
mod edit;
use crate::{Issue, Workspace, WorkspaceBinding, chain_path};
pub use edit::{Change, Edit};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use u_forge_core::schema::package::{Candidate, InvalidDefault, Release};
use u_forge_core::{
    KnowledgeGraph, PropertyIssue,
    graph::migration::MigrationPreview,
    queue::CancellationToken,
    schema::package::{Identity, load_chain},
};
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
    pending: Option<Pending>,
}

struct Pending {
    id: Uuid,
    graph: KnowledgeGraph,
    preview: MigrationPreview,
    staging: TempDir,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub draft: Uuid,
    pub preview: Uuid,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Export {
    pub expected_revision: String,
}

fn copy_chain(from: &Path, to: &Path, target: &Identity) -> anyhow::Result<()> {
    let chain = load_chain(from, &target.ontology, target.version)?;
    anyhow::ensure!(
        chain.last().map(Release::identity) == Some(target),
        "Package changed"
    );
    for release in chain {
        release.publish(to)?;
    }
    Ok(())
}

fn invalid(error: anyhow::Error) -> Issue {
    let mut issue = Issue::new("invalid_draft", format!("{error:#}"));
    if let Some(default) = error.downcast_ref::<InvalidDefault>() {
        issue.fields.push(PropertyIssue::ValidationFailed {
            key: default.field.clone(),
            message: default.message.clone(),
        });
    }
    issue
}

impl Draft {
    fn inspect(&self, current: bool) -> Value {
        let before = self.base.source();
        let after = &self.candidate;
        let changed = before
            .definitions
            .keys()
            .chain(after.definitions.keys())
            .filter(|key| before.definitions.get(*key) != after.definitions.get(*key))
            .collect::<std::collections::BTreeSet<_>>();
        json!({
            "draft": self.id, "current": current, "base": self.base.identity(),
            "changed_types": changed, "before": before, "after": after
        })
    }

    fn validate(&self) -> Result<Release, Issue> {
        self.candidate
            .clone()
            .validate(Some(&self.base))
            .map_err(invalid)
    }

    fn preview(&mut self, world: Workspace) -> Result<Value, Issue> {
        let release = self.validate()?;
        let staging = tempfile::tempdir().map_err(anyhow::Error::from)?;
        copy_chain(&world.packages, staging.path(), self.base.identity())?;
        release.publish(staging.path())?;
        let preview = world
            .graph
            .preview_migration(staging.path(), release.identity(), None)?;
        let id = Uuid::new_v4();
        let result = json!({"draft":self.id,"preview":id,"base_revision":self.revision,"report":preview.report(),"summary":preview.report().summary()});
        self.pending = Some(Pending {
            id,
            graph: world.graph,
            preview,
            staging,
        });
        Ok(result)
    }

    fn apply(&mut self, approval: Approval, root: &Path) -> Result<Value, Issue> {
        let pending = self
            .pending
            .take_if(|p| p.id == approval.preview)
            .ok_or_else(|| Issue::new("stale_preview", "Review a fresh preview"))?;
        let report = pending.preview.report();
        if report.steps.iter().any(|s| !s.conflicts.is_empty()) {
            return Err(Issue::new(
                "blocked",
                "Resolve migration conflicts before applying",
            ));
        }
        // Make the verified chain durable *before* commit. A losing writer
        // can leave an unreferenced digest, never a reserved version or a
        // committed world whose source files still need to be moved.
        let destination = chain_path(root, &report.target)?;
        std::fs::create_dir_all(&destination).map_err(anyhow::Error::from)?;
        copy_chain(pending.staging.path(), &destination, &report.target)?;
        pending
            .graph
            .apply_migration(&pending.preview, &CancellationToken::new())
            .map_err(|e| Issue::new("stale_preview", format!("{e:#}")))?;
        Ok(json!({"committed":report.target}))
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Start {
    pub expected_revision: String,
    pub version: u32,
    /// Replay the exact next release from the designated package directory.
    pub exported_sha256: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DraftId {
    pub draft: Uuid,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Inspect {
    /// Omit to inspect the session's current draft after a lost reply.
    pub draft: Option<Uuid>,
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
    InspectDraft(Inspect),
    EditDraft(Edit),
    ValidateDraft(DraftId),
    PreviewDraft(DraftId),
    ApplyDraft(Approval),
    ExportRelease(Export),
    DiscardDraft(DraftId),
}

impl Session {
    /// Host configuration only. None grants ordinary fact operations only.
    pub fn launch(binding: WorkspaceBinding, output: Option<PathBuf>) -> anyhow::Result<Self> {
        let output = output.map(|path| path.canonicalize()).transpose()?;
        if let Some(path) = &output {
            anyhow::ensure!(
                path.is_dir() && !path.starts_with(binding.storage.db_path.canonicalize()?),
                "Select an existing export directory outside the scratch universe"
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

    fn current(&mut self, id: Uuid, world: &Workspace) -> Result<&mut Draft, Issue> {
        let draft = self.draft(id)?;
        if draft.revision != world.status()?.revision {
            draft.pending = None;
            return Err(Issue::new(
                "stale_revision",
                "Base changed; inspect and discard before restarting",
            ));
        }
        Ok(draft)
    }

    pub fn execute(&mut self, operation: SchemaOperation) -> Result<Value, Issue> {
        use SchemaOperation::*;
        let output = self
            .output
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
                let candidate = if let Some(digest) = request.exported_sha256 {
                    let mut chain = load_chain(output, &candidate.ontology, candidate.version)?;
                    let target = chain
                        .pop()
                        .ok_or_else(|| Issue::new("invalid_draft", "Empty export"))?;
                    if target.identity().sha256 != digest
                        || chain.last().map(Release::identity) != Some(world.release.identity())
                    {
                        return Err(Issue::new(
                            "invalid_draft",
                            "Export does not match requested target and active predecessor",
                        ));
                    }
                    target.source().clone()
                } else {
                    candidate
                };
                let id = Uuid::new_v4();
                let reply = json!({"draft": id, "base": world.release.identity(), "version": candidate.version});
                self.draft = Some(Draft {
                    id,
                    revision,
                    pending: None,
                    base: world.release,
                    candidate,
                });
                Ok(reply)
            }
            InspectDraft(request) => {
                let draft = self
                    .draft
                    .as_ref()
                    .filter(|d| request.draft.is_none_or(|id| id == d.id))
                    .ok_or_else(|| Issue::new("stale_draft", "No matching draft revision"))?;
                Ok(draft.inspect(draft.revision == world.status()?.revision))
            }
            EditDraft(request) => {
                let draft = self.current(request.draft, &world)?;
                let mut candidate = draft.candidate.clone();
                request.change.apply(&mut candidate).map_err(invalid)?;
                draft.candidate = candidate;
                draft.pending = None;
                draft.id = Uuid::new_v4();
                Ok(json!({"draft":draft.id}))
            }
            ValidateDraft(request) => {
                let release = self.current(request.draft, &world)?.validate()?;
                Ok(json!({"target":release.identity()}))
            }
            PreviewDraft(request) => self.current(request.draft, &world)?.preview(world),
            ApplyDraft(request) => {
                let root = self.binding.storage.db_path.clone();
                let result = self.current(request.draft, &world)?.apply(request, &root)?;
                self.draft = None;
                Ok(result)
            }
            ExportRelease(request) => {
                if request.expected_revision != world.status()?.revision {
                    return Err(Issue::new(
                        "stale_revision",
                        "Rediscover the active release",
                    ));
                }
                copy_chain(&world.packages, output, world.release.identity())?;
                Ok(json!({"exported":world.release.identity()}))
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
    fn competing_sessions_keep_the_losing_draft_and_reopen_the_winner() -> anyhow::Result<()> {
        use SchemaOperation::*;
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("scratch");
        let world = Workspace::initialize(
            &root,
            Initialize::Legacy {
                directory: "tests/fixtures/harbor".into(),
                ontology: "harbor".into(),
            },
        )?;
        let prepare = |field: &str| -> anyhow::Result<_> {
            let mut session = Session::launch(
                WorkspaceBinding::bind(root.clone())?,
                Some(tmp.path().into()),
            )?;
            let start = session.execute(StartDraft(Start {
                expected_revision: world.status()?.revision,
                version: 2,
                exported_sha256: None,
            }))?;
            let edits = session.execute(EditDraft(Edit {
                draft: serde_json::from_value(start["draft"].clone())?,
                change: Change::Property {
                    object: "ship".into(),
                    field: field.into(),
                    declaration: serde_json::from_value(json!({"type":"string"}))?,
                },
            }))?;
            let draft = serde_json::from_value(edits["draft"].clone())?;
            let review = session.execute(PreviewDraft(DraftId { draft }))?;
            let preview = serde_json::from_value(review["preview"].clone())?;
            Ok((session, Approval { draft, preview }))
        };
        let (mut left, a) = prepare("flag")?;
        let (mut right, b) = prepare("sail")?;
        let accepted = left.execute(ApplyDraft(a))?;
        let draft = b.draft;
        assert_eq!(
            right.execute(ApplyDraft(b)).unwrap_err().code,
            "stale_revision"
        );
        let inspect = right.execute(InspectDraft(Inspect { draft: Some(draft) }))?;
        assert_eq!(inspect["current"], false);
        assert_eq!(inspect["changed_types"], json!(["ship"]));
        assert!(inspect["after"]["definitions"]["ship"]["properties"]["sail"].is_object());
        let reopened = Workspace::open(&root)?;
        assert_eq!(accepted["committed"], json!(reopened.status()?.package));
        Ok(())
    }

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
                exported_sha256: None,
            })
        };
        let binding = WorkspaceBinding::bind(root.clone())?;
        let mut disabled = Session::launch(binding.clone(), None)?;
        assert_eq!(disabled.execute(start()).unwrap_err().code, "denied");
        let recover = SchemaOperation::InspectDraft(Inspect { draft: None });
        assert_eq!(disabled.execute(recover).unwrap_err().code, "denied");
        assert!(Session::launch(binding.clone(), Some(root.join("packages"))).is_err());
        let mut session = Session::launch(binding, Some(tmp.path().into()))?;
        let result = session.execute(start())?;
        let draft = serde_json::from_value(result["draft"].clone())?;
        assert_eq!(session.execute(start()).unwrap_err().code, "draft_exists");
        let inspect = || SchemaOperation::InspectDraft(Inspect { draft: None });
        assert_eq!(session.execute(inspect())?["after"]["version"], 2);
        session.execute(SchemaOperation::DiscardDraft(DraftId { draft }))?;
        assert_eq!(session.execute(inspect()).unwrap_err().code, "stale_draft");
        assert_eq!(Workspace::open(&root)?.status()?.revision, revision);
        Ok(())
    }
}
