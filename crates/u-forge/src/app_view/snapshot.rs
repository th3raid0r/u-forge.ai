//! AppView owns one subscriber and at most one build. Changes during a
//! build advance a generation, not a queue of tasks or cloned snapshots.
use super::*;
use crate::node_panel::TypeGroup;

#[derive(Default)]
pub(super) struct SnapshotRefresh {
    task: Option<gpui::Task<()>>,
    generation: u64,
    recovering_lag: bool,
}

struct Build {
    graph: Arc<KnowledgeGraph>,
    generation: u64,
    revision: u64,
    open_tabs: Vec<ObjectId>,
}

impl Build {
    fn capture(view: &AppView, cx: &Context<AppView>) -> Self {
        Self {
            graph: view.state.graph.clone(),
            generation: view.snapshot_refresh.generation,
            revision: view.state.graph.canvas_revision(),
            open_tabs: view
                .node_editor
                .read(cx)
                .tabs
                .iter()
                .map(|tab| tab.node_id)
                .collect(),
        }
    }

    fn current(&self, view: &AppView) -> bool {
        Arc::ptr_eq(&self.graph, &view.state.graph)
            && self.generation == view.snapshot_refresh.generation
            // Includes mutations still waiting in the subscriber's debounce
            // window, plus drag release and Save All (no broadcast).
            && self.revision == self.graph.canvas_revision()
    }
}

fn tab_patches(
    graph: &KnowledgeGraph,
    ids: impl IntoIterator<Item = ObjectId>,
) -> HashMap<ObjectId, u_forge_core::GraphEdit> {
    ids.into_iter()
        .filter_map(|id| graph.begin_patch(id).ok().map(|edit| (id, edit)))
        .collect()
}

impl AppView {
    pub(super) fn refresh_graph_changes(
        &mut self,
        batch: GraphChangeBatch,
        cx: &mut Context<Self>,
    ) {
        self.snapshot_refresh.recovering_lag |= batch.lagged_messages > 0;
        if let Some(ids) = batch.metadata_ids
            && !self.state.snapshot_needs_rebuild
        {
            let result = self
                .state
                .snapshot
                .write()
                .refresh_node_metadata(&self.state.graph, &ids);
            match result {
                Ok(true) => {
                    self.node_panel
                        .update(cx, |panel, cx| panel.refresh_metadata(&ids, cx));
                    let affected = self
                        .node_editor
                        .read(cx)
                        .tabs
                        .iter()
                        .filter(|tab| !tab.dirty && ids.contains(&tab.node_id))
                        .map(|tab| tab.node_id);
                    let patches = tab_patches(&self.state.graph, affected);
                    self.notify_snapshot_changed(patches, cx);
                    return;
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(%error, "Metadata refresh failed; rebuilding snapshot")
                }
            }
        }
        self.request_snapshot(cx);
    }

    pub(super) fn request_snapshot(&mut self, cx: &mut Context<Self>) {
        self.state.snapshot_needs_rebuild = true;
        self.snapshot_refresh.generation = self.snapshot_refresh.generation.wrapping_add(1);
        if self.snapshot_refresh.task.is_some() {
            return;
        }

        let mut build = Build::capture(self, cx);
        self.snapshot_refresh.task = Some(cx.spawn(async move |this, cx| {
            loop {
                let graph = build.graph.clone();
                let open_tabs = std::mem::take(&mut build.open_tabs);
                let result = cx
                    .background_executor()
                    .spawn(
                        async move {
                            let snapshot = u_forge_graph_view::build_snapshot(&graph)?;
                            let groups = NodePanel::build_groups(&snapshot);
                            let patches = tab_patches(&graph, open_tabs);
                            anyhow::Ok((snapshot, groups, patches))
                        }
                        .instrument(tracing::info_span!("graph_snapshot_build")),
                    )
                    .await;
                let Ok(Some(next)) = this.update(cx, |view, cx| {
                    if !build.current(view) {
                        return Some(Build::capture(view, cx));
                    }
                    view.snapshot_refresh.task = None;
                    match result {
                        Ok((snapshot, groups, patches)) => {
                            view.publish_snapshot(snapshot, groups, patches, cx)
                        }
                        // Keep the previous scene and the recovery flag. The next
                        // event (even a rename) retries, without a hot error loop.
                        Err(error) => tracing::warn!(%error, "Failed to rebuild graph snapshot"),
                    }
                    None
                }) else {
                    break;
                };
                build = next;
            }
        }));
    }

    fn publish_snapshot(
        &mut self,
        mut snapshot: GraphSnapshot,
        groups: Vec<TypeGroup>,
        patches: HashMap<ObjectId, u_forge_core::GraphEdit>,
        cx: &mut Context<Self>,
    ) {
        let deleted = self
            .selection
            .read(cx)
            .selected_node_id
            .is_some_and(|id| !snapshot.id_to_idx.contains_key(&id));
        self.graph_canvas.update(cx, |canvas, _| {
            canvas.reconcile_snapshot_refresh(&mut snapshot)
        });
        *self.state.snapshot.write() = snapshot;
        self.state.snapshot_needs_rebuild = false;
        if std::mem::take(&mut self.snapshot_refresh.recovering_lag) {
            self.state.graph_lag_recoveries = self.state.graph_lag_recoveries.saturating_add(1);
        }
        if deleted {
            self.selection
                .update(cx, |selection, cx| selection.clear(cx));
        }
        self.node_panel
            .update(cx, |panel, cx| panel.refresh_groups(groups, cx));
        // Adding or removing a type can reassign custom colors in cached results.
        self.search_panel.update(cx, |_, cx| cx.notify());
        self.notify_snapshot_changed(patches, cx);
    }

    fn notify_snapshot_changed(
        &mut self,
        patches: HashMap<ObjectId, u_forge_core::GraphEdit>,
        cx: &mut Context<Self>,
    ) {
        self.graph_canvas.update(cx, |canvas, cx| {
            canvas.refresh_viewpoint(&self.state.graph, cx)
        });
        self.node_editor.update(cx, |editor, cx| {
            editor.refresh_clean_tabs(patches, cx);
            cx.notify();
        });
        // Assistant links resolve names and availability from this snapshot.
        self.chat_panel
            .update(cx, |panel, cx| panel.refresh_citations(cx));
        cx.notify();
    }
}
