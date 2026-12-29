use super::*;
use anyhow::{Context as _, Result, ensure};
use std::path::{Path, PathBuf};
use u_forge_core::{
    SchemaIngestion, SchemaPreview,
    graph::migration::MigrationPreview,
    schema::package::{Origin, load_chain},
};

#[cfg(test)]
mod tests;

enum Approval {
    Definitions(Box<SchemaPreview>),
    Package(Box<MigrationPreview>),
}

struct Review {
    message: String,
    action: &'static str,
    approval: Option<Approval>,
}

impl Review {
    fn blocked(message: String) -> Self {
        Self {
            message,
            action: "",
            approval: None,
        }
    }

    fn definitions(result: Result<SchemaPreview>) -> Self {
        let preview = match result {
            Ok(preview) => preview,
            Err(error) => {
                return Self::blocked(format!(
                    "Cannot preview these rules. Check the definitions or choose a specific .ontology.json release file for a package upgrade, then preview again.\n{error:#}"
                ));
            }
        };
        let blocked = !preview.conflicts().is_empty();
        let mut message = if blocked {
            format!(
                "These rules conflict with existing facts. This import cannot repair them. Edit the listed facts under the current rules or correct the definitions, then preview again.\n{}",
                preview.conflicts().join("\n")
            )
        } else {
            "Definitions only. Existing facts need no repairs and will not change. Keep the original rules for use after restart. You may need to reopen drafts or restart Assistant runs.".to_owned()
        };
        if !preview.has_imported_schemas() {
            message.push_str("\nNo imported schemas will remain. Data import will be unavailable.");
        }
        message.push('\n');
        message.push_str(&preview.changes().join("\n"));
        Self {
            message,
            action: "Apply definitions",
            approval: (!blocked).then(|| Approval::Definitions(Box::new(preview))),
        }
    }

    fn package(preview: MigrationPreview) -> Self {
        let report = preview.report();
        if report.steps.is_empty() {
            return Self::blocked(format!(
                "{} v{} is already installed. No changes needed.",
                report.target.ontology, report.target.version
            ));
        }
        let blocked = report.steps.iter().any(|step| !step.conflicts.is_empty());
        let repairs = preview.changes_facts();
        let mut message = if blocked {
            "Upgrade blocked. No changes will be applied, including earlier steps. Correct the listed facts under the current rules or ask the package author for a compatible release, then preview again."
        } else if repairs {
            "This upgrade changes existing facts. Rules and repairs apply together. Save a checkpoint first: returning to previous definitions cannot undo repairs."
        } else {
            "Package rules and version only. Existing facts will be unchanged."
        }.to_owned();
        if let Some(root) = &report.adopt {
            message.push_str(&format!(
                "\nYour standalone rules match {} v{}.",
                root.ontology, root.version
            ));
            if !blocked {
                message.push_str(" Approval adopts this as the starting release.");
            }
        } else if let Some(current) = &report.installed {
            message.push_str(&format!(
                "\nCurrent: {} v{}.",
                current.ontology, current.version
            ));
        }
        message.push_str(&format!(
            "\nTarget: {} v{}",
            report.target.ontology, report.target.version
        ));
        if !blocked && report.steps.len() > 1 {
            message.push_str(
                "\nThe steps below show intermediate changes. Only the final result is saved.",
            );
        }
        describe_repairs(&mut message, &preview);
        message.push_str(&format!("\n\nPackage details\n{}", report.summary()));
        Self {
            message,
            action: if repairs {
                "Apply repairs"
            } else {
                "Apply package"
            },
            approval: (!blocked).then(|| Approval::Package(Box::new(preview))),
        }
    }
}

fn describe_repairs(message: &mut String, preview: &MigrationPreview) {
    let report = preview.report();
    let name = |id| preview.node_name(id).unwrap_or("Object");
    for step in &report.steps {
        for conflict in &step.conflicts {
            let owner = conflict
                .node
                .map(|id| format!("{}: ", name(id)))
                .unwrap_or_default();
            message.push_str(&format!(
                "\nv{} blocked: {owner}{conflict}",
                step.release.version
            ));
            if let Some(edge) = &conflict.edge {
                for (side, anchor) in [("Source", &edge.from_anchor), ("Target", &edge.to_anchor)] {
                    if let Some(anchor) = anchor {
                        message
                            .push_str(&format!("\n{side}: {}[{}]", anchor.collection, anchor.key));
                    }
                }
            }
        }
    }
    for step in &report.steps {
        for node in step.nodes.iter().filter(|node| node.before != node.after) {
            message.push_str(&format!(
                "\nv{} · {} ({}) [{}]",
                step.release.version,
                name(node.id),
                node.object,
                node.id
            ));
            for (from, to) in &node.renames {
                message.push_str(&format!(
                    "\nMove {from} → {to}, keeping {}",
                    node.before[from]
                ));
            }
            for field in &node.defaults {
                message.push_str(&format!(
                    "\nFill missing {field} with {}",
                    node.after[field]
                ));
            }
        }
    }
}

/// A directory is still a definitions import. Only an explicitly selected
/// release file identifies a migration target; never guess the latest version.
fn preview_package(graph: &KnowledgeGraph, path: &Path) -> Result<MigrationPreview> {
    let directory = path.parent().context("Missing package folder")?;
    let (ontology, version) = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".ontology.json"))
        .and_then(|stem| stem.rsplit_once(".v"))
        .context("Expected a release named like coast.v2.ontology.json")?;
    let number = version.parse::<u32>().context("Invalid package version")?;
    ensure!(
        version == number.to_string(),
        "Use the original release filename"
    );
    let chain = load_chain(directory, ontology, number)?;
    let target = chain.last().context("Missing release")?.identity();
    let adopt = if graph
        .list_schemas()?
        .iter()
        .any(|s| s == "imported_schemas")
        && graph.installed_package(directory)?.is_none()
    {
        let root = &chain[0];
        ensure!(
            matches!(root.source().origin, Origin::Legacy),
            "This universe has standalone rules, not an installed package. Choose a compatible schema.json or request a package with a matching legacy starting release."
        );
        Some(root.identity())
    } else {
        None
    };
    graph.preview_migration(directory, target, adopt)
}

impl AppView {
    pub(super) fn review_import(
        &mut self,
        path: PathBuf,
        focus: FocusHandle,
        cx: &mut Context<Self>,
    ) {
        let graph = &self.state.graph;
        let review = if !path.is_dir() && path.to_string_lossy().ends_with(".ontology.json") {
            match preview_package(graph, &path) {
                Ok(preview) => Review::package(preview),
                Err(error) => Review::blocked(format!(
                    "Cannot upgrade this universe. Choose a release for its current rules and keep all original predecessor files beside it. If the starting rules differ, ask the package author for a matching upgrade.\n{error:#}"
                )),
            }
        } else {
            Review::definitions(
                SchemaIngestion::load_import_directory(&path)
                    .and_then(|definition| graph.preview_imported_schemas(definition)),
            )
        };
        self.show_schema_review(review, "Review schema import", Some(path), focus, cx);
    }

    /// Keep the exact approval handle. Core rechecks the world and, for a
    /// package, the selected lineage. Dismissal drops the candidate.
    fn show_schema_review(
        &mut self,
        review: Review,
        title: &str,
        path: Option<PathBuf>,
        focus: FocusHandle,
        cx: &mut Context<Self>,
    ) {
        let Review {
            mut message,
            action,
            approval,
        } = review;
        if let Some(path) = &path {
            let mut source = format!("From {}\n", path.display());
            if matches!(approval, Some(Approval::Definitions(_))) {
                source.push_str("This replaces any installed package version.\n");
            }
            message.insert_str(0, &source);
        }
        let modal = cx.new(|_| {
            let modal = ConfirmationModal::new(title.into(), message, action.into(), focus.clone())
                .with_cancel_label("Decline");
            if approval.is_none() {
                modal.cancel_only()
            } else {
                modal
            }
        });
        let cancelled = cx.subscribe(&modal, |this, _, _: &ConfirmationCancelled, cx| {
            this.confirmation = None;
            this._confirmation_subs.clear();
            this.state.data_status = Some("Rules and facts unchanged".into());
            cx.notify();
        });
        self._confirmation_subs = vec![cancelled];
        if let Some(approval) = approval {
            let accepted = cx.subscribe(&modal, move |this, _, _: &ConfirmationAccepted, cx| {
                this.confirmation = None;
                this._confirmation_subs.clear();
                if let Err(error) = this.apply_schema_change(&approval, path.as_deref(), cx) {
                    this.show_schema_review(
                        Review::blocked(format!(
                            "No changes applied. Check the current rules and facts, then preview again.\n{error:#}"
                        )),
                        "Schema change failed",
                        path.clone(),
                        focus.clone(),
                        cx,
                    );
                }
                cx.notify();
            });
            self._confirmation_subs.push(accepted);
        }
        self.confirmation = Some(modal);
        cx.notify();
    }

    fn apply_schema_change(
        &mut self,
        approval: &Approval,
        path: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let token = CancellationToken::new();
        let graph = &self.state.graph;
        let loaded = match approval {
            Approval::Definitions(preview) => {
                self.previous_schemas = Some(graph.activate_schemas(preview, &token)?);
                self.state.data_status = Some(
                    "Definitions applied. File → Import Schema → Preview previous to reconsider."
                        .into(),
                );
                preview.has_imported_schemas()
            }
            Approval::Package(preview) => {
                graph.apply_migration(preview, &token)?;
                if preview.changes_facts() {
                    self.publish_saved_search(cx);
                }
                self.previous_schemas = None;
                let target = &preview.report().target;
                self.state.data_status =
                    Some(format!("Applied {} v{}", target.ontology, target.version));
                true
            }
        };
        if let Some(path) = path {
            self.state.schema_dir = path.to_owned();
        }
        self.state.schema_loaded = loaded;
        self.setup_panel
            .update(cx, |panel, _| panel.set_schema_loaded(loaded));
        Ok(())
    }

    pub(super) fn review_schemas(
        &mut self,
        result: Result<SchemaPreview>,
        title: &str,
        focus: FocusHandle,
        cx: &mut Context<Self>,
    ) {
        self.show_schema_review(Review::definitions(result), title, None, focus, cx);
    }
}
