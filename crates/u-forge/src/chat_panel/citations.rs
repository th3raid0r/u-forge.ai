//! A UUID identifies a record, but an import can reuse it after deletion.
//! Pin the handle on delivery, independently of how the dock presents evidence.
use super::*;
use crate::chat_history::CitationBindings;
use std::cell::RefCell;
use u_forge_core::ObjectId;
use uuid::Uuid;

#[cfg(test)]
mod tests;

pub(super) type CitationCache = RefCell<HashMap<(Uuid, ObjectId), Option<String>>>;

impl CitationBindings {
    fn capture(graph: &KnowledgeGraph, world: Uuid, ids: &[ObjectId]) -> Self {
        let handles = ids
            .iter()
            .filter_map(|&id| Some((id, graph.citation_handle(world, id).ok()??)))
            .collect();
        Self { world, handles }
    }
}

impl ChatPanel {
    /// A historical mutation binding identifies just its own turn. Never
    /// promote it to a session origin or carry it across an unbound prompt.
    pub(super) fn restore_messages(
        store: &ChatHistoryStore,
        session: &ChatSessionSummary,
        graph: Option<&KnowledgeGraph>,
        cx: &mut App,
    ) -> anyhow::Result<Vec<Entity<ChatMessageView>>> {
        let active = graph.and_then(|graph| graph.world_id().ok());
        let mut origin = session.world_id;
        let mut pins = Vec::new();
        let mut rows = Vec::new();
        for (key, stored) in store.load_rows(&session.id)? {
            rows.push(cx.new(|cx| {
                let mut row = ChatMessageView::from_stored(stored, cx);
                if matches!(row.role, ChatMessageRole::User | ChatMessageRole::Macro) {
                    let turn = row.mutation_run.as_ref().map(MutationRun::world_id);
                    origin = match (session.world_id, turn) {
                        (Some(session), Some(turn)) if session != turn => None,
                        (session, turn) => session.or(turn),
                    };
                }
                if row.citations.is_none()
                    && let (Some(graph), Some(world)) = (graph, origin)
                    && Some(world) == active
                    && !row.reference_ids().is_empty()
                {
                    let binding = CitationBindings::capture(graph, world, row.reference_ids());
                    pins.push((key, binding.clone()));
                    row.citations = Some(binding);
                }
                row
            }));
        }
        if let Err(error) = store.pin_citations(&pins) {
            tracing::warn!(%error, "Could not retain legacy Assistant citation handles");
        }
        Ok(rows)
    }

    /// Only newly delivered evidence can take its origin from this workspace.
    /// A continuation in a different world cannot repoint the saved session.
    pub(super) fn capture_citations(&self, row: &mut ChatMessageView) {
        if row.citations.is_some() || row.reference_ids().is_empty() {
            return;
        }
        let Some((graph, _)) = &self.workspace else {
            return;
        };
        let origin = self
            .current_session_id
            .as_ref()
            .and_then(|id| self.session_list.iter().find(|s| s.id == *id))
            .and_then(|s| s.world_id)
            .or_else(|| graph.world_id().ok());
        row.citations =
            origin.map(|world| CitationBindings::capture(graph, world, row.reference_ids()));
    }

    pub(crate) fn refresh_citations(&mut self, cx: &mut Context<Self>) {
        self.citation_cache.get_mut().clear();
        cx.notify();
    }

    /// Cache the current mapping only until the next graph notification.
    /// Activation rechecks the exact handle against the graph, not this cache.
    pub(super) fn citation_target<'a>(
        &self,
        row: &'a ChatMessageView,
        id: ObjectId,
    ) -> Option<(Uuid, &'a str)> {
        let binding = row.citations.as_ref()?;
        let handle = binding.handles.get(&id)?;
        let (graph, _) = self.workspace.as_ref()?;
        let mut cache = self.citation_cache.borrow_mut();
        let current = cache
            .entry((binding.world, id))
            .or_insert_with(|| graph.citation_handle(binding.world, id).ok().flatten());
        (current.as_ref() == Some(handle)).then_some((binding.world, handle))
    }
}
