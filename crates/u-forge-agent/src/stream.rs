#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::sync::Arc;

use u_forge_core::lemonade::{
    ChatEvent, ChatEventSink, ChatRunContext, ChatRunError, ChatRunHandle, ChatRunOutcome,
};
use u_forge_core::{MutationRun, ReasoningPolicy};

use crate::agent::{AgentParams, GraphAgent, HistoryMessage};
use crate::budget::ContextHook;

/// Mutations commit through the normal tools. Their optional embedding work
/// cannot recursively queue behind its own chat, so coalesce changed IDs and
/// run it after Pi releases the grant, under the same parent cancellation.
#[derive(Clone)]
pub(crate) struct AgentTools {
    pub(crate) writes: crate::report::WriteLog,
    pub(crate) progress: Option<crate::budget::Progress>,
    next_mutation: Arc<std::sync::Mutex<MutationDelivery>>,
    pub(crate) ontology: Arc<u_forge_core::EffectiveOntology>,
    pub(crate) cancellation: u_forge_core::queue::CancellationToken,
    pending: Arc<std::sync::Mutex<DeferredEmbeddings>>,
}

#[derive(Default)]
struct DeferredEmbeddings {
    hints: HashSet<u_forge_core::ObjectId>,
    sweep: bool,
}

impl AgentTools {
    // Pi's sequential dispatch orders both mutation tools in one namespace.
    // Provider IDs still correlate messages, never persisted operations.
    pub(crate) fn issue(&self) -> MutationDelivery {
        let mut next = self.next_mutation.lock().expect("mutation cursor poisoned");
        let delivery = next.clone();
        next.slot += 1;
        delivery
    }

    pub(crate) fn advance_selection(
        &self,
        request: &u_forge_core::MutationRequest,
        receipt: &u_forge_core::MutationReceipt,
    ) {
        let mut next = self.next_mutation.lock().expect("mutation cursor poisoned");
        request.advance_selection(&mut next.run, receipt);
    }

    pub(crate) fn new(
        run: MutationRun,
        ontology: Arc<u_forge_core::EffectiveOntology>,
        cancellation: u_forge_core::queue::CancellationToken,
    ) -> Self {
        Self {
            next_mutation: Arc::new(std::sync::Mutex::new(MutationDelivery { run, slot: 0 })),
            ontology,
            cancellation,
            writes: Default::default(),
            progress: None,
            pending: Default::default(),
        }
    }

    pub(crate) fn check_revision(
        &self,
        edit: &u_forge_core::GraphEdit,
    ) -> Result<(), u_forge_core::EditError> {
        if !std::ptr::eq(self.ontology.as_ref(), edit.ontology()) {
            return Err(u_forge_core::EditError::OntologyChanged);
        }
        Ok(())
    }

    pub(crate) fn defer(&self, refreshed: Option<Vec<u_forge_core::ObjectId>>) {
        let mut pending = self.pending.lock().expect("pending indexing poisoned");
        if let Some(ids) = refreshed {
            pending.hints.extend(ids);
        } else {
            pending.sweep = true;
        }
    }

    pub(crate) fn take_pending(&self) -> Option<u_forge_core::EmbeddingPlan> {
        let work = std::mem::take(&mut *self.pending.lock().expect("pending indexing poisoned"));
        if work.sweep {
            Some(u_forge_core::EmbeddingPlan::embed_all())
        } else if !work.hints.is_empty() {
            Some(u_forge_core::EmbeddingPlan::rechunk(
                work.hints.into_iter().collect(),
            ))
        } else {
            None
        }
    }
}

/// Explicit host binding for redelivery outside a stream.
#[derive(Clone)]
pub struct MutationDelivery {
    pub run: MutationRun,
    pub slot: u64,
}

pub struct AgentRunRequest {
    pub model_id: String,
    pub prompt: String,
    pub history: Vec<HistoryMessage>,
    pub reasoning: ReasoningPolicy,
    pub params: AgentParams,
    pub context: ChatRunContext,
}

impl GraphAgent {
    /// Start the whole Pi operation, including profile acquisition, on Tokio.
    pub fn start_run(self: Arc<Self>, request: AgentRunRequest) -> ChatRunHandle {
        self.start_with_provider(request, None)
    }

    pub fn start_with_provider(
        self: Arc<Self>,
        request: AgentRunRequest,
        provider: Option<u_forge_core::lemonade::LemonadeChatProvider>,
    ) -> ChatRunHandle {
        if request.params.assistant_mode == u_forge_core::AssistantMode::Chat {
            return self.start_chat(request, provider);
        }
        let run = match self.graph.begin_mutation_run(None, true) {
            Ok(run) => run,
            Err(error) => {
                return request
                    .context
                    .start(move |_| async move { Err(ChatRunError::Agent(error.to_string())) });
            }
        };
        self.start_bound(request, provider, run)
    }

    /// Retries supply the original binding, captured before model admission.
    pub fn start_bound(
        self: Arc<Self>,
        request: AgentRunRequest,
        provider: Option<u_forge_core::lemonade::LemonadeChatProvider>,
        run: MutationRun,
    ) -> ChatRunHandle {
        self.start_bound_reported(request, provider, run).0
    }

    /// Keep the second handle until completion, including on Stop or a tool limit.
    pub fn start_bound_reported(
        self: Arc<Self>,
        request: AgentRunRequest,
        provider: Option<u_forge_core::lemonade::LemonadeChatProvider>,
        run: MutationRun,
    ) -> (ChatRunHandle, crate::WriteReportHandle) {
        if request.params.assistant_mode == u_forge_core::AssistantMode::Chat {
            let report = crate::report::WriteLog::default().handle(self.graph.clone());
            return (self.start_chat(request, provider), report);
        }
        self.start_pi(request, provider, run)
    }
}

/// The exact text appended to an answer and the IDs that produced it.
/// Script output is not verified provenance or a commit receipt.
#[derive(Debug)]
pub struct ScriptSources {
    pub suffix: String,
    pub entries: std::collections::BTreeMap<String, u_forge_core::ObjectId>,
}

/// Reconstruct the same suffix from a delivered or stored run_js value.
pub fn script_sources(value: &str) -> Option<ScriptSources> {
    #[derive(serde::Deserialize)]
    struct Cited {
        #[serde(rename = "sourceIds")]
        ids: std::collections::BTreeMap<String, u_forge_core::ObjectId>,
    }
    // Serde also accepts a positional sequence for a struct. A result such
    // as [{}] is a list of facts, not an explicit request to clear sources.
    if !value.trim_start().starts_with('{') {
        return None;
    }
    let cited = serde_json::from_str::<Cited>(value).ok()?;
    let mut text = String::new();
    for (label, id) in &cited.ids {
        if text.is_empty() {
            text.push_str("\n\nScript sources:");
        }
        text.push_str(&format!("\n- {label}: `{id}`"));
    }
    Some(ScriptSources {
        suffix: text,
        entries: cited.ids,
    })
}

impl ContextHook {
    // Reads and errors leave prior citations intact. Only an explicit map
    // replaces them, including an empty map to clear them.
    pub(crate) fn observe_script_value(&self, value: &str) {
        if let Some(sources) = script_sources(value) {
            self.set_script_sources(sources.suffix);
        }
    }

    pub(crate) async fn finish_answer(
        &self,
        sink: &ChatEventSink,
        mut answer: String,
    ) -> ChatRunOutcome {
        let sources = self.take_script_sources();
        if !sources.is_empty() {
            answer.push_str(&sources);
            sink.send(ChatEvent::TextDelta(sources)).await?;
        }
        Ok(Some(answer))
    }
}
