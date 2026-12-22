//! Ordinary GM turns only. Rig's Bridge owns protocol admission; neither the
//! worker nor its result determines authority, slot order or committed identities.
use std::{path::PathBuf, sync::Arc, time::Duration};

use rig::tool::{Tool, ToolContext};
use rig_js_codemode::{
    RUN_JS,
    bridge::{Action, Bridge, Ended, Limits},
    protocol::{HostToWorker, ToolReply, WorkerToHost},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use u_forge_core::{
    KnowledgeGraph, ObjectId,
    queue::{CancellationToken, InferenceError, TimeoutClass},
};
use u_forge_js_worker::{Failure, OUTPUT_LIMIT_ERROR, Worker};

use super::{
    FtsSearchTool, HybridSearchTool, SemanticSearchTool, ToolError, UpsertEdgeTool, UpsertNodeTool,
    ViewpointTool, mutation::MutationOutcome, validation,
};
use crate::stream::AgentTools;

const LIMITS: Limits = Limits {
    max_code_bytes: u_forge_js_worker::MAX_CODE_BYTES,
    max_calls: u_forge_js_worker::MAX_CALLS,
    max_in_flight: 1,
    max_output_bytes: u_forge_js_worker::FRAME,
    max_message_bytes: u_forge_js_worker::FRAME,
    timeout: Duration::from_secs(5),
    boot_timeout: Duration::from_secs(1),
};
static WORKERS: Semaphore = Semaphore::const_new(2);
const READ: &str = "read";
const EDIT: &str = "edit";
const NAMES: [&str; 8] = [
    validation::FTS_NAME,
    validation::HYBRID_NAME,
    validation::SEMANTIC_NAME,
    validation::VIEWPOINT_NAME,
    EDIT,
    READ,
    validation::UPSERT_NODE_NAME,
    validation::UPSERT_EDGE_NAME,
];

pub(super) const DESCRIPTION: &str = "Async JavaScript function body in code; no imports or IO. Await calls sequentially. \
For multi-step questions resolve names AND fetch, page, join and filter facts in this script. Do not stop at IDs. \
For citations return {facts, sourceIds:{name:hit.id}}. The app adds the IDs automatically; answer with facts and item keys only. \
Discover inside run_js: return help() to list, help('relationship') to search, help('graph.related') for a signature and runnable example. \
Discover saved macros with help('macro'); await macro(name, params) returns a composable JS value. \
Await graph.* for JS values (exact names, node facts, edges, active object_schema and edge_schema via graph.read); tools.* returns text. \
For personal knowledge use only graph.viewpoint for evidence, never GM reads or search. \
Only when asked to write: inspect graph.upsert_node, graph.upsert_edge or graph.edit first. No schema edits. Refusals throw and are reported by call number even if caught. Commits survive failure; never retry writes. \
Return relevant facts with source IDs; aim for at most 32K tokens (200K maximum). Logs discarded. 5 seconds, 32 calls, 8 writes.";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Program {
    code: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Read {
    Stats,
    Exact {
        name: String,
        #[serde(default)]
        offset: usize,
    },
    Node {
        id: String,
    },
    Edges {
        id: String,
        #[serde(default)]
        offset: usize,
    },
    ObjectSchema {
        name: String,
        schema: Option<String>,
    },
    EdgeSchema {
        name: String,
    },
}

#[derive(Serialize)]
struct Versioned<T> {
    #[serde(flatten)]
    fact: T,
    version: [u8; 32],
}

// Do not advertise a path merely because it exists. Ready follows sandbox setup.
pub(crate) async fn available(path: PathBuf) -> bool {
    let Ok(permit) = WORKERS.try_acquire() else {
        return false;
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let Ok(mut worker) = Worker::spawn(&path, LIMITS.boot_timeout) else {
            return false;
        };
        let Ok(frame) = tokio::runtime::Handle::current().block_on(worker.next()) else {
            return false;
        };
        matches!(serde_json::from_str(&frame), Ok(WorkerToHost::Ready))
    })
    .await
    .unwrap_or(false)
}

#[derive(Clone)]
pub(crate) struct CodeMode {
    pub(crate) macros: Arc<[crate::ScriptMacro]>,
    pub(crate) path: PathBuf,
    pub(crate) graph: Arc<KnowledgeGraph>,
    pub(crate) tools: AgentTools,
    pub(crate) hybrid: HybridSearchTool,
    pub(crate) semantic: SemanticSearchTool,
    pub(crate) nodes: UpsertNodeTool,
    pub(crate) edges: UpsertEdgeTool,
}

struct Stop(CancellationToken);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl Tool for CodeMode {
    const NAME: &'static str = RUN_JS;
    type Error = ToolError;
    type Args = Value;
    type Output = Value;

    fn description(&self) -> String {
        DESCRIPTION.into()
    }
    fn parameters(&self) -> Value {
        validation::CODE_MODE.parameters()
    }
    fn map_error(&self, error: ToolError) -> rig::tool::ToolExecutionError {
        error.into_rig()
    }

    async fn call(&self, _: &mut ToolContext, raw: Value) -> Result<Value, ToolError> {
        let Program { code } = validation::decode(RUN_JS, raw)?;
        self.run(code, None).await
    }
}

impl CodeMode {
    pub(crate) async fn run(
        &self,
        code: String,
        params: Option<serde_json::Map<String, Value>>,
    ) -> Result<Value, ToolError> {
        let bridge = Bridge::new(LIMITS, code, NAMES.map(String::from).into())
            .map_err(|e| ToolError::Input(format!("Not started: {e}; shorten the UTF-8 source")))?;
        let permit = WORKERS
            .try_acquire()
            .map_err(|_| ToolError::Input("Not started: Code Mode workers busy".into()))?;
        let mut host = self.clone();
        let stop = Stop(self.tools.cancellation.child_token());
        host.tools.cancellation = stop.0.clone();
        host.hybrid = host.hybrid.during_generation(stop.0.clone());
        host.semantic = host.semantic.during_generation(stop.0.clone());
        host.nodes = host.nodes.during_generation(host.tools.clone());
        host.edges = host.edges.during_generation(host.tools.clone());
        // Keep the spawning thread alive through reap (Linux PDEATHSIG). The
        // same permit covers synchronous graph work even if Rig drops us.
        let mut job = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            tokio::runtime::Handle::current().block_on(host.execute(bridge, params))
        });
        let result = tokio::select! {
            result = &mut job => result,
            _ = tokio::time::sleep(LIMITS.timeout) => {
                // Fence publication, then collect any winning commit.
                stop.0.time_out(TimeoutClass::Operation);
                job.await
            }
        };
        result.map_err(|_| {
            ToolError::Diagnostic("Host stopped; check receipts before further edits".into())
        })
    }

    async fn execute(
        &self,
        bridge: Bridge,
        params: Option<serde_json::Map<String, Value>>,
    ) -> Value {
        let mut committed = Vec::new();
        let mut refused = Vec::new();
        let write_refusals = self.tools.writes.script_refusals();
        let result = self
            .drive(bridge, params, &mut committed, &mut refused)
            .await;
        let mut reply = json!({"committed":committed,"refused":refused});
        let details = write_refusals();
        if !details.is_empty() {
            reply["write_refusals"] = Value::Object(details);
        }
        let error = match result {
            Ok(value) => {
                // Count the actual model-visible JSON, including escaping and
                // receipts. The continuation still has to fit the model window.
                const MAX_RESULT_TOKENS: usize = 200_000;
                reply["value"] = Value::String(value);
                let text = reply.to_string();
                if text.len() <= MAX_RESULT_TOKENS
                    || crate::budget::count_tokens(&text) <= MAX_RESULT_TOKENS
                {
                    return reply;
                }
                reply.as_object_mut().unwrap().remove("value");
                "script result exceeds 200,000 tokens; return fewer facts".into()
            }
            Err(error) => error,
        };
        reply["error"] = Value::String(error);
        reply["retry"] = Value::Bool(false);
        reply
    }

    async fn drive(
        &self,
        mut bridge: Bridge,
        params: Option<serde_json::Map<String, Value>>,
        committed: &mut Vec<MutationOutcome>,
        refused: &mut Vec<u64>,
    ) -> Result<String, String> {
        let token = &self.tools.cancellation;
        token.check_cancelled().map_err(stopped)?;
        let mut worker = Worker::spawn(&self.path, LIMITS.timeout).map_err(|e| e.to_string())?;
        let mut boot = true;
        let mut searches_and_writes = 0;
        let mut last_refusal = None;
        loop {
            let raw = tokio::select! {
                biased;
                _ = token.cancelled() => return Err(stopped(token.error())),
                frame = worker.next() => frame.map_err(|e| e.to_string())?,
                _ = tokio::time::sleep(LIMITS.boot_timeout), if boot => return Err(Failure::Unavailable.to_string()),
            };
            boot = false;
            let mut actions = bridge.on_message(&raw);
            while let Some(action) = actions.pop() {
                match action {
                    Action::Post(message) => {
                        // Include Bridge refusals (unknown names) too, without
                        // copying arguments, raw names or exceptions into history.
                        if let HostToWorker::ToolReply {
                            id,
                            result: ToolReply::Error { .. },
                        } = &message
                        {
                            refused.push(*id);
                        }
                        // Extend only the local exec frame; neither names nor
                        // argument values are interpolated into JavaScript.
                        let frame = if matches!(message, HostToWorker::Exec { .. }) {
                            let mut exec =
                                serde_json::to_value(message).map_err(|_| "invalid program")?;
                            exec["bindings"] =
                                json!({"macros":self.macros.as_ref(), "params":params});
                            exec.to_string()
                        } else {
                            serde_json::to_string(&message).map_err(|_| "invalid reply")?
                        };
                        worker.post(frame).map_err(|e| e.to_string())?;
                    }
                    Action::CallTool { id, name, args } => {
                        token.check_cancelled().map_err(stopped)?;
                        let reply = match self
                            .dispatch(id, &name, args, committed, &mut searches_and_writes)
                            .await
                        {
                            Ok(text) => ToolReply::Ok { text },
                            Err(reason) => {
                                last_refusal = Some((id, reason));
                                ToolReply::Error {
                                    message: reason.into(),
                                }
                            }
                        };
                        actions.extend(bridge.on_reply(id, reply));
                    }
                    // Bridge::result includes console text. Never forward logs or exceptions.
                    Action::End(Ended::Returned(value)) => return Ok(value),
                    Action::End(Ended::Threw(error)) if error == OUTPUT_LIMIT_ERROR => {
                        return Err(
                            "Worker result exceeds the 8 MiB frame; return fewer facts".into()
                        );
                    }
                    Action::End(Ended::Threw(_)) => {
                        // A refusal might have been caught. Report it separately
                        // from the exception, using only fixed host guidance.
                        return Err(match last_refusal {
                            Some((id, reason)) => {
                                format!("JavaScript failed; call {id} was refused: {reason}")
                            }
                            None if !refused.is_empty() => {
                                "JavaScript failed; check refused tool names with help()".into()
                            }
                            None => "JavaScript failed; check syntax, inputs and memory use".into(),
                        });
                    }
                    Action::End(_) => return Err(Failure::Protocol.to_string()),
                }
            }
        }
    }

    async fn dispatch(
        &self,
        call: u64,
        name: &str,
        args: Value,
        committed: &mut Vec<MutationOutcome>,
        searches_and_writes: &mut u32,
    ) -> Result<String, &'static str> {
        // Charge before validation. Local reads and viewpoint paging consume
        // only the worker's total allowance. Nested macros use this same loop.
        if !matches!(name, READ | validation::VIEWPOINT_NAME) {
            *searches_and_writes += 1;
            if *searches_and_writes > 32 {
                let reason = "Limit of 32 search and write attempts combined; use local reads.";
                if let Some(operation) = write_operation(name) {
                    self.tools
                        .writes
                        .begin(operation, Some(call))
                        .refuse(reason);
                }
                return Err(reason);
            }
        }
        if name == READ {
            let read = validation::decode_read(args).ok_or("invalid read")?;
            let graph = &self.graph;
            let ontology = &self.tools.ontology;
            let id = |s: &str| ObjectId::parse_str(s).map_err(|_| "invalid UUID");
            return match read {
                Read::Stats => {
                    let stats = graph.get_stats().map_err(|_| "world report failed")?;
                    encode(&json!({"nodes":stats.node_count,"relationships":stats.edge_count}))
                }
                Read::Exact { name, offset } => encode(
                    &graph
                        .find_exact(&name, offset)
                        .map_err(|_| "lookup failed")?,
                ),
                Read::Node { id: key } => {
                    let Some(fact) = graph
                        .get_object(id(&key)?)
                        .map_err(|_| "node read failed")?
                    else {
                        return encode(&Value::Null);
                    };
                    // Reject oversized raw facts before canonicalizing for the version.
                    encode(&fact)?;
                    let version = fact.revision_digest().map_err(|_| "node version failed")?;
                    encode(&Versioned { fact, version })
                }
                Read::Edges { id: key, offset } => {
                    let Some(page) = graph
                        .incident_edges(id(&key)?, offset)
                        .map_err(|_| "edge read failed")?
                    else {
                        return encode(&Value::Null);
                    };
                    encode(&page)?;
                    let items = page
                        .items
                        .into_iter()
                        .map(|fact| {
                            let version =
                                fact.revision_digest().map_err(|_| "edge version failed")?;
                            Ok(Versioned { fact, version })
                        })
                        .collect::<Result<Vec<_>, &'static str>>()?;
                    encode(&u_forge_core::graph::read::Page {
                        items,
                        next_offset: page.next_offset,
                    })
                }
                Read::ObjectSchema { name, schema } => encode(
                    &ontology
                        .object(&name, schema.as_deref())
                        .map(|s| s.definition),
                ),
                Read::EdgeSchema { name } => encode(&ontology.edge(&name).map(|s| s.definition)),
            };
        }
        // Reuse the normal validation, retrieval and viewpoint projection.
        // Search replies are evidence text, not JSON receipts.
        let mut context = ToolContext::new();
        let read = match name {
            validation::FTS_NAME => {
                FtsSearchTool::new(self.graph.clone())
                    .call(&mut context, args)
                    .await
            }
            validation::HYBRID_NAME => self.hybrid.call(&mut context, args).await,
            validation::SEMANTIC_NAME => self.semantic.call(&mut context, args).await,
            validation::VIEWPOINT_NAME => {
                ViewpointTool::new(self.graph.clone(), self.tools.cancellation.clone())
                    .call(&mut context, args)
                    .await
            }
            _ => return self.write(call, name, args, committed).await,
        };
        let text = read.map_err(|_| "read refused")?;
        if text.len() > u_forge_js_worker::FRAME {
            return Err(REPLY_TOO_LARGE);
        }
        Ok(text)
    }

    async fn write(
        &self,
        call: u64,
        name: &str,
        args: Value,
        committed: &mut Vec<MutationOutcome>,
    ) -> Result<String, &'static str> {
        let operation = write_operation(name).ok_or("unknown operation")?;
        let refuse = |reason| {
            self.tools
                .writes
                .begin(operation, Some(call))
                .refuse(reason)
        };
        let selector_size = |field: &str| {
            encode(&args[field])
                .map(|value| value.len())
                .inspect_err(|_| refuse("The link selector is too large."))
        };
        // Bound the authoritative outcome list before issuing a slot. Each
        // move yields at most two directed keys. Bound the serialized selectors
        // (including escaping), not the unrelated property/metadata payload.
        if committed.len() >= 8 {
            let reason = "The script reached 8 committed writes; check the receipts.";
            refuse(reason);
            return Err(reason);
        }
        if (name == EDIT && (selector_size("edge")? > 512 || selector_size("to")? > 192))
            || args["edge_type"]
                .as_str()
                .is_some_and(|label| label.len() > 128)
        {
            let reason = "The link selector or type is too large.";
            refuse(reason);
            return Err(reason);
        }
        let outcome = match name {
            EDIT => {
                self.nodes
                    .edit(
                        validation::decode_edit(args)
                            .ok_or("invalid edit")
                            .inspect_err(|_| {
                                refuse("Check the edit operation, IDs and required fields.")
                            })?,
                        call,
                    )
                    .await
            }
            validation::UPSERT_NODE_NAME => {
                self.nodes
                    .upsert(
                        args.try_into()
                            .inspect_err(|_| {
                                refuse("Check the required item name, type and properties.")
                            })
                            .map_err(|_| "invalid node")?,
                        Some(call),
                    )
                    .await
            }
            validation::UPSERT_EDGE_NAME => {
                let guidance = if args.get("metadata").is_some() {
                    "Only graph.edit supports link metadata. See help('graph.edit') for the link format."
                } else {
                    "Check the required source, target and link type."
                };
                self.edges
                    .upsert(
                        args.try_into()
                            .inspect_err(|_| refuse(guidance))
                            .map_err(|_| "invalid edge")?,
                        Some(call),
                    )
                    .await
            }
            _ => return Err("unknown operation"),
        }
        .map_err(|_| "write refused")?;
        committed.push(outcome);
        encode(committed.last().expect("just recorded"))
    }
}

fn stopped(error: InferenceError) -> String {
    match error {
        InferenceError::TimedOut { .. } => Failure::Timeout.to_string(),
        _ => "cancelled".into(),
    }
}

fn write_operation(name: &str) -> Option<crate::WriteOperation> {
    use crate::WriteOperation;
    match name {
        EDIT => Some(WriteOperation::Edit),
        validation::UPSERT_NODE_NAME => Some(WriteOperation::UpsertNode),
        validation::UPSERT_EDGE_NAME => Some(WriteOperation::UpsertEdge),
        _ => None,
    }
}

const REPLY_TOO_LARGE: &str = "Host reply exceeds 8 MiB; request less data at once.";

// Fail closed on overflow, without allocating an unbounded JSON string or
// truncating a fact. The worker also checks the final escaped frame.
fn encode(value: &impl Serialize) -> Result<String, &'static str> {
    use bytes::BufMut;
    let mut bytes = Vec::new();
    let writer = (&mut bytes).limit(u_forge_js_worker::FRAME).writer();
    serde_json::to_writer(writer, value).map_err(|_| REPLY_TOO_LARGE)?;
    String::from_utf8(bytes).map_err(|_| "invalid reply")
}
