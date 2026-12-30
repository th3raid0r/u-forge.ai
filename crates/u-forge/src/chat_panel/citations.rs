//! A UUID identifies a record, but an import can reuse it after deletion.
//! Pin the handle on delivery, independently of how the dock presents evidence.
use super::*;
use crate::chat_history::CitationBindings;
use std::{cell::RefCell, collections::HashSet};
use u_forge_core::ObjectId;
use uuid::Uuid;

#[cfg(test)]
mod tests;

pub(super) type CitationCache = RefCell<HashMap<(Uuid, ObjectId), Option<String>>>;

// A missing key means no evidence yet. A present None means unavailable
// or contradictory evidence: never replace it with a lookup of today's UUID.
type Observed = HashMap<ObjectId, Option<String>>;
type Operations = HashMap<(Uuid, ObjectId), Option<String>>;

#[derive(Debug, Default)]
pub(super) struct TurnEvidence {
    observed: Observed,
    sources: Option<Observed>,
    // Presentation follows the latest explicit source map even when no
    // graph is available to resolve it, or a stored row already has pins.
    pub(super) supplied: Option<Arc<u_forge_agent::ScriptSources>>,
    operations: Operations,
}

#[derive(Default)]
pub(super) struct RetryHistory {
    pub(super) chat_world: Option<Uuid>,
    reports: Vec<(crate::chat_message::Recovery, Option<CitationBindings>)>,
    // Tool rows also pin operations, but don't replace a saved report.
    reported: HashSet<Uuid>,
    operations: Operations,
}

impl RetryHistory {
    pub fn remember(&mut self, row: &ChatMessageView) {
        if let Some(row_report) = row.recovery()
            && let Some(report) = row_report.saved_changes(&mut self.reported)
        {
            self.reports.push((report, row.citations.clone()));
        }
        for receipt in row.receipts() {
            if let Some(op) = receipt.operation {
                for &id in &receipt.ids {
                    let original = row.citations.as_ref().and_then(|pin| pin.handles.get(&id));
                    self.operations
                        .entry((op, id))
                        .or_insert_with(|| original.cloned());
                }
            }
        }
    }
}

fn observe(map: &mut Observed, id: ObjectId, handle: Option<String>) {
    map.entry(id)
        .and_modify(|previous| {
            if *previous != handle {
                *previous = None;
            }
        })
        .or_insert(handle);
}

impl TurnEvidence {
    pub fn retry(
        &mut self,
        history: RetryHistory,
    ) -> Vec<(crate::chat_message::Recovery, Option<CitationBindings>)> {
        self.operations = history.operations;
        history.reports
    }

    pub(super) fn observe_context(&mut self, context: &u_forge_core::search::ChatContext) {
        for item in &context.excerpts {
            observe(&mut self.observed, item.id, Some(item.handle.clone()));
        }
    }

    fn observe_script(&mut self, row: &ChatMessageView) {
        if row.role == ChatMessageRole::ToolCall
            && let Some(map) = row.script_sources()
        {
            self.supplied = Some(map.clone());
        }
    }

    fn capture(
        &mut self,
        graph: &KnowledgeGraph,
        world: Uuid,
        row: &ChatMessageView,
    ) -> CitationBindings {
        let mut pins = CitationBindings {
            world: Some(world),
            ..Default::default()
        };
        let mut writes = Observed::new();
        for receipt in row.receipts() {
            // Publication can precede delivery by an arbitrary amount. Only
            // the writer's receipt (or an earlier pin) proves which rows won.
            let committed = receipt
                .operation
                .and_then(|op| graph.mutation_citations(world, op).ok())
                .unwrap_or_default();
            for &id in &receipt.ids {
                let handle = receipt.operation.and_then(|op| {
                    self.operations
                        .entry((op, id))
                        .or_insert_with(|| committed.get(&id).map(|(handle, _)| handle.clone()))
                        .clone()
                });
                observe(&mut writes, id, handle);
            }
        }

        let answer = row.bind_answer_handles(|handle| {
            let id = graph.resolve_citation_handle(world, handle).ok()??;
            // A new incarnation in prose cannot retarget a script source.
            // Legacy lists may not have a corresponding tool map.
            if row.has_script_sources()
                && self.sources.as_ref().map_or_else(
                    || row.reference_ids().contains(&id),
                    |map| map.contains_key(&id),
                )
            {
                return None;
            }
            pins.handles.insert(id, handle.to_owned());
            Some(id)
        });
        for &id in answer.as_deref().unwrap_or_else(|| row.reference_ids()) {
            if pins.handles.contains_key(&id) {
                continue;
            }
            let inherited = if row.role == ChatMessageRole::Assistant {
                // The latest script map also owns its IDs in fragments
                // delivered before reasoning splits off the source list.
                if let Some(map) = &self.sources
                    && (row.has_script_sources() || map.contains_key(&id))
                {
                    // A missing pin in the map is final. Only IDs outside
                    // the map can inherit independent ordinary evidence.
                    let pin = map.get(&id).or_else(|| self.observed.get(&id));
                    Some(pin.cloned().flatten())
                } else {
                    self.observed.get(&id).cloned()
                }
            } else if row.role == ChatMessageRole::ToolCall
                && let Some(handle) = row.tool_handle(id)
            {
                // The result can predate delivery and a UUID can be reused in
                // between. Pin the supplied pair, not today's incarnation.
                Some(Some(handle.to_owned()))
            } else {
                writes.get(&id).cloned()
            };
            let handle =
                inherited.unwrap_or_else(|| graph.citation_handle(world, id).ok().flatten());
            if row.role == ChatMessageRole::ToolCall {
                observe(&mut self.observed, id, handle.clone());
            }
            if let Some(handle) = handle {
                pins.handles.insert(id, handle);
            }
        }
        if row.role == ChatMessageRole::ToolCall
            && let Some(map) = row.script_sources()
        {
            self.sources = Some(
                map.entries
                    .values()
                    .map(|&id| (id, pins.handles.get(&id).cloned()))
                    .collect(),
            );
        }
        pins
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
        let mut evidence = TurnEvidence::default();
        let mut rows = Vec::new();
        for (key, stored) in store.load_rows(&session.id)? {
            rows.push(cx.new(|cx| {
                let mut row = ChatMessageView::from_stored(stored, evidence.supplied.clone(), cx);
                evidence.observe_script(&row);
                if matches!(row.role, ChatMessageRole::User | ChatMessageRole::Macro) {
                    evidence = TurnEvidence::default();
                    origin = origin_for_turn(
                        session.world_id,
                        row.chat
                            .as_ref()
                            .map(|turn| turn.world)
                            .or_else(|| row.mutation_run.as_ref().map(MutationRun::world_id)),
                    );
                    if let Some(context) = row.chat.as_ref().and_then(|turn| turn.context.as_ref())
                        && Some(context.world) == origin
                    {
                        evidence.observe_context(context);
                    }
                }
                if let Some(binding) = &mut row.citations {
                    // Contradictory provenance is not a fresh lookup opportunity.
                    if binding.world != origin {
                        binding.handles.clear();
                    }
                } else if let (Some(graph), Some(world)) = (graph, origin)
                    && Some(world) == active
                    && row.has_references()
                {
                    row.pending_pin = Some((key, evidence.capture(graph, world, &row)));
                }
                row
            }));
        }
        if let Err(error) = Self::commit_legacy_pins(store, &rows, cx) {
            tracing::warn!(%error, "Could not retain legacy Assistant citation handles")
        }
        Ok(rows)
    }

    /// Retry a failed claim with its original row ID and observation before
    /// replacing a transcript. Never look up the UUID again on save.
    pub(super) fn commit_legacy_pins(
        store: &ChatHistoryStore,
        rows: &[Entity<ChatMessageView>],
        cx: &mut App,
    ) -> anyhow::Result<()> {
        let (pending, pins): (Vec<_>, Vec<_>) = rows
            .iter()
            .filter_map(|row| Some((row, row.read(cx).pending_pin.clone()?)))
            .unzip();
        if !pending.is_empty() {
            for (row, binding) in pending.into_iter().zip(store.pin_citations(pins)?) {
                row.update(cx, |row, _| {
                    let (_, original) = row.pending_pin.take().unwrap();
                    row.set_citations(if binding.world == original.world {
                        binding
                    } else {
                        CitationBindings::default()
                    });
                });
            }
        }
        Ok(())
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

    pub(super) fn capture_citations(&mut self, row: &mut ChatMessageView) {
        self.run_reducer.evidence.observe_script(row);
        if row.citations.is_some()
            || (!row.has_references() && row.role != ChatMessageRole::ToolCall)
        {
            return;
        }
        let Some((graph, _)) = &self.workspace else {
            return;
        };
        row.set_citations(match self.delivery_origin(graph) {
            Some(world) => self.run_reducer.evidence.capture(graph, world, row),
            None => CitationBindings::default(),
        });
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
        self.current_citation(world, id, handle)
            .then_some((world, handle))
    }

    pub(super) fn current_citation(&self, world: Uuid, id: ObjectId, handle: &str) -> bool {
        let Some((graph, _)) = &self.workspace else {
            return false;
        };
        let mut cache = self.citation_cache.borrow_mut();
        let current = cache
            .entry((world, id))
            .or_insert_with(|| graph.citation_handle(world, id).ok().flatten());
        current.as_deref() == Some(handle)
    }
}
