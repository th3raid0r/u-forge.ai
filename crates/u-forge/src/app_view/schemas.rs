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
        let preview = match result {
            Ok(preview) => preview,
            Err(error) => {
                self.state.data_status = Some(format!("Schema preview failed: {error:#}"));
                cx.notify();
                return;
            }
        };
        let blocked = !preview.conflicts().is_empty();
        let mut message = if blocked {
            format!(
                "Activation blocked. Decline, correct the schema files or manually edit these facts under the current rules, then preview again.\n{}",
                preview.conflicts().join("\n")
            )
        } else {
            "Only definitions change. Returning to previous rules will not undo lore edits. Save a copy of the original schema files for use after restart. Open drafts and Assistant runs may need to be restarted.".to_owned()
        };
        if !preview.has_imported_schemas() {
            message.push_str("\nNo imported schemas will remain. Data import will be unavailable.");
        }
        if let Some(path) = &directory {
            message.push_str(&format!("\nFrom {}", path.display()));
        }
        message.push('\n');
        message.push_str(&preview.changes().join("\n"));
        let modal = cx.new(|cx| {
            let modal = ConfirmationModal::new(
                title.into(),
                message,
                "Apply definitions".into(),
                focus,
                cx,
            )
            .with_cancel_label("Decline");
            if blocked { modal.cancel_only() } else { modal }
        });
        let cancelled = cx.subscribe(&modal, |this, _, _: &ConfirmationCancelled, cx| {
            this.confirmation = None;
            this._confirmation_subs.clear();
            this.state.data_status = Some("Definitions unchanged".into());
            cx.notify();
        });
        self._confirmation_subs = vec![cancelled];
        if !blocked {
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
