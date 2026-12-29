//! Evidence for one execution, not the lifetime of a retry binding. Only host
//! operation names, fixed guidance and graph receipt identities leave this module.
use std::sync::{Arc, Mutex};
use u_forge_core::{
    EdgeKey, EditError, KnowledgeGraph, MutationReceipt, MutationRequest, ObjectId,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteOperation {
    UpsertNode,
    UpsertEdge,
    Edit,
    Patch,
    Replace,
    Visibility,
    Link,
    #[serde(rename = "update")]
    UpdateLink,
    Move,
    Unlink,
}

#[derive(Clone, Debug)]
pub struct WriteAttempt {
    /// Bridge call number within a script; None for ordinary tools.
    pub script_call: Option<u64>,
    pub operation: WriteOperation,
    pub status: WriteStatus,
}

#[derive(Clone, Debug)]
pub enum WriteStatus {
    Saved {
        operation_id: String,
        /// The subject, not an additional item change when edges is nonempty.
        node: ObjectId,
        /// For a move: removed key first, replacement second.
        edges: Vec<EdgeKey>,
        /// None when the durable receipt proves the write but not which
        /// delivery published it.
        replayed: Option<bool>,
    },
    /// No publication by this operation. The text is fixed host guidance.
    Refused(&'static str),
    /// Do not infer a zero-commit result or retry automatically.
    Unconfirmed,
}

impl WriteStatus {
    fn saved(receipt: &MutationReceipt, replayed: Option<bool>) -> Self {
        Self::Saved {
            operation_id: receipt.operation_id.to_string(),
            node: receipt.node,
            edges: receipt.edges.clone(),
            replayed,
        }
    }
}

/// One entry per attempted host write, in dispatch order. Reads (including
/// script help), unknown calls and script return values never become writes.
pub struct WriteReportHandle {
    graph: Arc<KnowledgeGraph>,
    log: WriteLog,
}

impl WriteReportHandle {
    /// After joining the run, a read-only turn needs no receipt or label lookups.
    pub fn has_attempts(&self) -> bool {
        !self.log.0.lock().unwrap().is_empty()
    }

    /// Resolve after joining the run, off the UI thread. A dropped Pi future
    /// can leave a blocking script host between publication and delivery.
    /// Never hold the report lock during SQLite I/O or inspect live graph rows.
    pub fn resolve(self) -> Vec<WriteAttempt> {
        let entries = self.log.0.lock().unwrap().clone();
        entries
            .into_iter()
            .map(|mut entry| {
                if let Some(request) = entry.pending
                    && let Ok(Some(receipt)) = self.graph.lookup_mutation(&request)
                {
                    entry.attempt.status = WriteStatus::saved(&receipt, None);
                }
                entry.attempt
            })
            .collect()
    }
}

#[derive(Clone, Default)]
pub(crate) struct WriteLog(Arc<Mutex<Vec<Entry>>>);

#[derive(Clone)]
struct Entry {
    attempt: WriteAttempt,
    pending: Option<MutationRequest>,
}

impl WriteLog {
    pub(crate) fn handle(&self, graph: Arc<KnowledgeGraph>) -> WriteReportHandle {
        WriteReportHandle {
            graph,
            log: self.clone(),
        }
    }

    /// Pi dispatches sequentially within a run. Capture the boundary here:
    /// each script restarts Bridge numbering, but the run log is append-only.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub(crate) fn script_refusals(
        &self,
    ) -> impl FnOnce() -> serde_json::Map<String, serde_json::Value> + use<> {
        let log = self.clone();
        let start = log.0.lock().unwrap().len();
        move || {
            log.0.lock().unwrap()[start..]
                .iter()
                .filter_map(|entry| {
                    let WriteAttempt {
                        script_call: Some(call),
                        operation,
                        status: WriteStatus::Refused(reason),
                    } = &entry.attempt
                    else {
                        return None;
                    };
                    Some((
                        call.to_string(),
                        serde_json::json!({"operation":operation,"reason":reason}),
                    ))
                })
                .collect()
        }
    }

    pub(crate) fn begin(&self, operation: WriteOperation, script_call: Option<u64>) -> Attempt {
        let mut log = self.0.lock().unwrap();
        let index = log.len();
        log.push(Entry {
            attempt: WriteAttempt {
                operation,
                script_call,
                status: WriteStatus::Unconfirmed,
            },
            pending: None,
        });
        Attempt {
            log: self.clone(),
            index,
        }
    }
}

pub(crate) struct Attempt {
    log: WriteLog,
    index: usize,
}

// A reread cannot refresh a turn's original selection binding, whether
// the stale version was caught in a script edit or at publication.
pub(crate) const ITEM_CHANGED: &str =
    "The item changed. Review it and start a new turn for the remaining work.";
pub(crate) const RULES_CHANGED: &str =
    "The universe rules changed. Reload them and start a new turn.";
const RETRY_CONFLICT: &str = "This retry would change an earlier operation. Start a new turn.";

impl Attempt {
    fn finish(&self, status: WriteStatus) {
        let entry = &mut self.log.0.lock().unwrap()[self.index];
        entry.pending = None;
        entry.attempt.status = status;
    }

    pub(crate) fn refuse(&self, reason: &'static str) {
        self.finish(WriteStatus::Refused(reason));
    }

    pub(crate) fn lookup(
        &self,
        graph: &KnowledgeGraph,
        request: &MutationRequest,
    ) -> Result<Option<MutationReceipt>, EditError> {
        // Record the slot before any live resolution (including endpoint names).
        // It stays pending through commit until a receipt or refusal wins.
        self.log.0.lock().unwrap()[self.index].pending = Some(request.clone());
        let result = graph.lookup_mutation(request);
        match &result {
            Ok(Some(saved)) => self.finish(WriteStatus::saved(saved, Some(true))),
            Err(EditError::RequestConflict(_)) => self.refuse(RETRY_CONFLICT),
            Err(_) => self.refuse("Check the original universe and whether editing is enabled."),
            Ok(None) => {}
        }
        result
    }

    pub(crate) fn commit(
        &self,
        graph: &KnowledgeGraph,
        request: &MutationRequest,
        edit: &u_forge_core::GraphEdit,
        token: &u_forge_core::queue::CancellationToken,
    ) -> Result<MutationReceipt, EditError> {
        let result = graph.commit_mutation(request, edit, token);
        match &result {
            Ok(receipt) => self.finish(WriteStatus::saved(
                receipt,
                Some(receipt.publication.is_none()),
            )),
            // If storage failed during publication, reconcile the slot instead
            // of claiming either success or a definite refusal.
            Err(EditError::Database(_)) => {}
            Err(error) => self.refuse(match error {
                EditError::MissingEndpoint(_) => {
                    "A link endpoint no longer exists. Check both items."
                }
                EditError::InvalidEdge { .. } | EditError::InvalidOperation(_) => {
                    "Check the link type, endpoints and anchors against the universe rules."
                }
                EditError::InvalidNode(_) => {
                    "Check the item type and properties against the universe rules."
                }
                EditError::RequestConflict(_) => RETRY_CONFLICT,
                EditError::NodeChanged(_) => ITEM_CHANGED,
                EditError::Deleted(_) => {
                    "The item no longer exists. Choose an existing item and start a new turn."
                }
                EditError::EdgeChanged(_) => {
                    "The link changed. Review its current endpoints and version."
                }
                EditError::OntologyChanged => RULES_CHANGED,
                EditError::PreexistingViolation { .. } => {
                    "An existing link violates the universe rules. Repair that link first."
                }
                EditError::AlreadyExists(_) => {
                    "The item already exists. Check the saved record before editing."
                }
                EditError::Cancelled(_) => "Stopped before saving.",
                _ => "Read the current item, links and rules before editing again.",
            }),
        }
        result
    }
}
