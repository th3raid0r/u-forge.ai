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
use u_forge_core::{KnowledgeGraph, ObjectId, queue::CancellationToken};
use u_forge_js_worker::{Failure, Worker};

use super::{ToolError, UpsertEdgeTool, UpsertNodeTool, mutation::MutationOutcome, validation};
use crate::stream::AgentTools;

const LIMITS: Limits = Limits {
    max_code_bytes: 16 * 1024,
    max_calls: 32,
    max_in_flight: 1,
    max_output_bytes: 4096,
    max_message_bytes: 128 * 1024,
    timeout: Duration::from_secs(5),
    boot_timeout: Duration::from_secs(1),
};
static WORKERS: Semaphore = Semaphore::const_new(2);
const READ: &str = "read";
const EDIT: &str = "edit";
const NAMES: [&str; 4] = [
    EDIT,
    READ,
    validation::UPSERT_NODE_NAME,
    validation::UPSERT_EDGE_NAME,
];

pub(super) const DESCRIPTION: &str = "GM only, never viewpoint. Async JavaScript body; no imports or IO. \
Use JSON.parse(await tools.read({op:'exact',name:'Mara'})) → {outcome:'missing'|'unique'|'ambiguous',candidates:{items:[{id,object_type}],next_offset}}. \
Other read arguments: {op:'node',id} → node or null; {op:'edges',id} → {items:[{from,to,edge_type,from_anchor?,to_anchor?,weight,metadata}],next_offset} or null. \
IDs are UUID strings. Pass offset on exact/edges for next page. {op:'object_schema',name,schema?} or {op:'edge_schema',name} → definition or null. \
Only when asked to write: tools.upsert_node and tools.upsert_edge take the ordinary tool arguments, return JSON text {operation_id,node_id,edges,replayed}. \
Await in order; use node_id for links. upsert_edge is plain only. \
For precise edits use tools.edit, same receipt. Copy version from node or edge read. \
{op:'patch',id,version,path,value} replaces an existing JSON Pointer relative to properties; {op:'replace',id,version,properties} replaces all properties. \
Relationship edge={from,to,edge_type}, each endpoint {id,anchor:null or {collection,key}}. \
{op:'link',edge,weight?,metadata?} creates only; {op:'update',edge,version,weight?,metadata?}; {op:'unlink',edge,version}; {op:'move',edge,version,to,metadata?} changes target endpoint. \
Metadata is a complete string map; omitted preserves it, required to move disclosures. No schema edits. Refusals throw and are reported by call number even if caught. Commits survive failure; never retry writes. \
Return only relevant facts with source IDs (4096 bytes); logs discarded. 5 seconds, 32 calls, 8 writes.";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Program {
    code: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Read {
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
    pub(crate) path: PathBuf,
    pub(crate) graph: Arc<KnowledgeGraph>,
    pub(crate) tools: AgentTools,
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
        let bridge = Bridge::new(LIMITS, code, NAMES.map(String::from).into())
            .map_err(|e| ToolError::Input(e.to_string()))?;
        let permit = WORKERS.try_acquire().map_err(|_| {
            ToolError::Input("Not started: workers busy; use ordinary tools".into())
        })?;
        let mut host = self.clone();
        let stop = Stop(self.tools.cancellation.child_token());
        host.tools.cancellation = stop.0.clone();
        host.nodes = host.nodes.during_generation(host.tools.clone());
        host.edges = host.edges.during_generation(host.tools.clone());
        // Keep the spawning thread alive through reap (Linux PDEATHSIG). The
        // same permit covers synchronous graph work even if Rig drops us.
        let mut job = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            tokio::runtime::Handle::current().block_on(host.execute(bridge))
        });
        let result = tokio::select! {
            result = &mut job => result,
            _ = tokio::time::sleep(LIMITS.timeout) => {
                stop.0.cancel(); // fence publication, then collect any winning commit
                job.await
            }
        };
        result.map_err(|_| {
            ToolError::Diagnostic("Host stopped; check receipts before further edits".into())
        })
    }
}

impl CodeMode {
    async fn execute(&self, bridge: Bridge) -> Value {
        let mut committed = Vec::new();
        let mut refused = Vec::new();
        let result = self.drive(bridge, &mut committed, &mut refused).await;
        match result {
            Ok(value) => json!({"value":value,"committed":committed,"refused":refused}),
            Err(error) => {
                json!({"error":error,"committed":committed,"refused":refused,"retry":false})
            }
        }
    }

    async fn drive(
        &self,
        mut bridge: Bridge,
        committed: &mut Vec<MutationOutcome>,
        refused: &mut Vec<u64>,
    ) -> Result<String, String> {
        let token = &self.tools.cancellation;
        token.check_cancelled().map_err(|_| "cancelled")?;
        let mut worker = Worker::spawn(&self.path, LIMITS.timeout).map_err(|e| e.to_string())?;
        let mut boot = true;
        loop {
            let raw = tokio::select! {
                biased;
                _ = token.cancelled() => return Err("cancelled or deadline exceeded".into()),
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
                        let frame = serde_json::to_string(&message).map_err(|_| "invalid reply")?;
                        worker.post(frame).map_err(|e| e.to_string())?;
                    }
                    Action::CallTool { id, name, args } => {
                        token.check_cancelled().map_err(|_| "cancelled")?;
                        let reply = match self.dispatch(&name, args, committed).await {
                            Ok(text) => ToolReply::Ok { text },
                            Err(reason) => ToolReply::Error {
                                message: reason.into(),
                            },
                        };
                        actions.extend(bridge.on_reply(id, reply));
                    }
                    // Bridge::result includes console text. Never forward logs or exceptions.
                    Action::End(Ended::Returned(value))
                        if value.len() <= LIMITS.max_output_bytes =>
                    {
                        return Ok(value);
                    }
                    Action::End(Ended::Returned(_)) => return Err("result too large".into()),
                    Action::End(_) => return Err("script failed or call refused".into()),
                }
            }
        }
    }

    async fn dispatch(
        &self,
        name: &str,
        args: Value,
        committed: &mut Vec<MutationOutcome>,
    ) -> Result<String, &'static str> {
        if name == READ {
            let read = validation::decode_read(args).ok_or("invalid read")?;
            let graph = &self.graph;
            let ontology = &self.tools.ontology;
            let id = |s: &str| ObjectId::parse_str(s).map_err(|_| "invalid UUID");
            return match read {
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
        // Bound the authoritative outcome list before issuing a slot. Each
        // move yields at most two directed keys. Bound the serialized selectors
        // (including escaping), not the unrelated property/metadata payload.
        if committed.len() >= 8
            || (name == EDIT
                && (encode(&args["edge"])?.len() > 512 || encode(&args["to"])?.len() > 192))
            || args["edge_type"]
                .as_str()
                .is_some_and(|label| label.len() > 128)
        {
            return Err("write limit exceeded");
        }
        let outcome = match name {
            EDIT => {
                self.nodes
                    .edit(validation::decode_edit(args).ok_or("invalid edit")?)
                    .await
            }
            validation::UPSERT_NODE_NAME => {
                self.nodes
                    .upsert(args.try_into().map_err(|_| "invalid node")?)
                    .await
            }
            validation::UPSERT_EDGE_NAME => {
                self.edges
                    .upsert(args.try_into().map_err(|_| "invalid edge")?)
                    .await
            }
            _ => return Err("unknown operation"),
        }
        .map_err(|_| "write refused")?;
        committed.push(outcome);
        encode(committed.last().expect("just recorded"))
    }
}

// Fail closed on overflow, without allocating an unbounded JSON string or
// truncating a fact. Leave room for the outer protocol's escaping.
fn encode(value: &impl Serialize) -> Result<String, &'static str> {
    let mut bytes = [0; 32 * 1024];
    let mut cursor = std::io::Cursor::new(bytes.as_mut_slice());
    serde_json::to_writer(&mut cursor, value).map_err(|_| "reply too large")?;
    let len = cursor.position() as usize;
    String::from_utf8(bytes[..len].to_vec()).map_err(|_| "invalid reply")
}
