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
        Self {
            world: Some(world),
            handles,
        }
    }
}

/// The session and a bound turn must agree. A legacy session supplies no
/// default; an unbound legacy prompt starts a new interval of unknown origin.
fn origin_for_turn(session: Option<Uuid>, turn: Option<Uuid>) -> Option<Uuid> {
    match (session, turn) {
        (Some(session), Some(turn)) if session != turn => None,
        (session, turn) => session.or(turn),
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
        let mut pending = Vec::new();
        let mut rows = Vec::new();
        for (key, stored) in store.load_rows(&session.id)? {
            let index = rows.len();
            rows.push(cx.new(|cx| {
                let mut row = ChatMessageView::from_stored(stored, cx);
                if matches!(row.role, ChatMessageRole::User | ChatMessageRole::Macro) {
                    origin = origin_for_turn(
                        session.world_id,
                        row.mutation_run.as_ref().map(MutationRun::world_id),
                    );
                }
                if let Some(binding) = &mut row.citations {
                    // Contradictory provenance is not a fresh lookup opportunity.
                    if binding.world != origin {
                        binding.handles.clear();
                    }
                } else if let (Some(graph), Some(world)) = (graph, origin)
                    && Some(world) == active
                    && !row.reference_ids().is_empty()
                {
                    let binding = CitationBindings::capture(graph, world, row.reference_ids());
                    pins.push((key, binding));
                    pending.push((index, world));
                }
                row
            }));
        }
        if !pins.is_empty() {
            // Keep the original text but publish no speculative links, even
            // temporarily, if the transaction couldn't durably claim them.
            match store.pin_citations(pins) {
                Ok(bindings) => {
                    for ((index, world), binding) in pending.into_iter().zip(bindings) {
                        if binding.world == Some(world) {
                            rows[index].update(cx, |row, _| row.citations = Some(binding));
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "Could not retain legacy Assistant citation handles")
                }
            }
        }
        Ok(rows)
    }

    /// Only a *new session* derives its origin from the workspace. A legacy
    /// continuation needs its own run; retry never borrows the open graph.
    fn delivery_origin(&self, graph: &KnowledgeGraph) -> Option<Uuid> {
        let session = match &self.current_session_id {
            None => graph.world_id().ok(),
            Some(id) => self.session_list.iter().find(|s| s.id == *id)?.world_id,
        };
        origin_for_turn(session, self.run_reducer.turn_world)
    }

    pub(super) fn capture_citations(&self, row: &mut ChatMessageView) {
        if row.citations.is_some() || row.reference_ids().is_empty() {
            return;
        }
        let Some((graph, _)) = &self.workspace else {
            return;
        };
        row.citations = Some(
            self.delivery_origin(graph)
                .map(|world| CitationBindings::capture(graph, world, row.reference_ids()))
                .unwrap_or_default(),
        );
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
        let world = binding.world?;
        let handle = binding.handles.get(&id)?;
        let (graph, _) = self.workspace.as_ref()?;
        let mut cache = self.citation_cache.borrow_mut();
        let current = cache
            .entry((world, id))
            .or_insert_with(|| graph.citation_handle(world, id).ok().flatten());
        (current.as_ref() == Some(handle)).then_some((world, handle))
    }
}
