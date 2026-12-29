use super::*;
use std::path::PathBuf;
use u_forge_core::SchemaPreview;

impl AppView {
    /// Keep the exact compiled preview in the subscription. Accept never
    /// re-reads the selected directory, and dismissal drops the candidate.
    pub(super) fn review_schemas(
        &mut self,
        result: anyhow::Result<SchemaPreview>,
        title: &str,
        directory: Option<PathBuf>,
        focus: FocusHandle,
        cx: &mut Context<Self>,
    ) {
        let mut message = match &result {
            Err(error) => format!(
                "Cannot preview these rules. Check the selected files and preview again.\n{error:#}"
            ),
            Ok(preview) if !preview.conflicts().is_empty() => format!(
                "These rules conflict with existing facts. This import cannot repair them. Edit the listed facts under the current rules or correct the definitions, then preview again.\n{}",
                preview.conflicts().join("\n")
            ),
            Ok(_) => "Definitions only. Existing facts need no repairs and will not change. Returning to previous rules won’t undo edits. Keep the original files for use after restart. You may need to reopen drafts or restart Assistant runs.".to_owned(),
        };
        if let Ok(preview) = &result {
            if !preview.has_imported_schemas() {
                message.push_str(
                    "\nNo imported schemas will remain. Data import will be unavailable.",
                );
            }
            message.push('\n');
            message.push_str(&preview.changes().join("\n"));
        }
        if let Some(path) = &directory {
            message.push_str(&format!("\nFrom {}", path.display()));
        }
        let applicable = result.ok().filter(|p| p.conflicts().is_empty());
        let modal = cx.new(|_| {
            let modal =
                ConfirmationModal::new(title.into(), message, "Apply definitions".into(), focus)
                    .with_cancel_label("Decline");
            if applicable.is_none() {
                modal.cancel_only()
            } else {
                modal
            }
        });
        let cancelled = cx.subscribe(&modal, |this, _, _: &ConfirmationCancelled, cx| {
            this.confirmation = None;
            this._confirmation_subs.clear();
            this.state.data_status = Some("Definitions unchanged".into());
            cx.notify();
        });
        self._confirmation_subs = vec![cancelled];
        if let Some(preview) = applicable {
            let accepted = cx.subscribe(&modal, move |this, _, _: &ConfirmationAccepted, cx| {
                this.confirmation = None;
                this._confirmation_subs.clear();
                match this.state.graph.activate_schemas(&preview,&CancellationToken::new()) {
                    Ok(previous) => {
                        this.previous_schemas = Some(previous);
                        if let Some(path) = &directory { this.state.schema_dir = path.clone(); }
                        let loaded = preview.has_imported_schemas();
                        this.state.schema_loaded = loaded;
                        this.setup_panel.update(cx, |panel, _| panel.set_schema_loaded(loaded));
                        this.state.data_status = Some("Definitions applied. File → Import Schema → Preview previous to reconsider.".into());
                    }
                    Err(error) => this.state.data_status = Some(format!("Definitions not applied: {error:#}")),
                }
                cx.notify();
            });
            self._confirmation_subs.push(accepted);
        }
        self.confirmation = Some(modal);
        cx.notify();
    }
}
