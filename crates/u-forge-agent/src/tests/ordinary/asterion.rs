//! Portable to the RC with its own start_bound_reported and worker.
//! Only the host entry point and support for prior history differ.
mod reads;
mod scripted;
pub(crate) use reads::Reads;

use crate::{
    AgentParams, AgentRunRequest, GraphAgent, HistoryMessage, WriteAttempt, WriteOperation,
    WriteReportHandle, WriteStatus,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use u_forge_core::{
    AgentBudgetConfig, AssistantMode, Edge, EdgeAnchor, EdgeKey, KnowledgeGraph, MutationRun,
    ReasoningPolicy, SchemaIngestion,
    ingest::pipeline,
    lemonade::{
        Capability, ChatEvent, ChatRunContext, ChatRunError, ChatRunHandle, LemonadeConnection,
        LemonadeRuntime, LemonadeRuntimeProfile, LemonadeServerCatalog, ModelSelector,
        ProviderFactory, ProviderSlot,
    },
    queue::InferenceError,
};

const MODEL: &str = "Gemma-4-E4B-it-GGUF";
const WINDOW: usize = 131_072;
const LOOKUP: &str = "Look up Rhea Olos's shared_with disclosure to Bren Kada anchored to secrets/pocketed-bug. Check Bren's viewpoint of Rhea. Quote only the exact message she told him, not the private source fact. Do not edit.";
const EDIT: &str = "Read Rhea Olos's existing shared_with disclosure to Bren Kada anchored to secrets/pocketed-bug. Update only that link's message to 'Switch to the spare channel.' Keep its when, weight and anchors unchanged. Read back the saved link and check Bren's viewpoint of Rhea. Do the edit and verification in one script. Quote the saved message and when. Do not change or quote the private source.";
const FOLLOW_UP: &str = "Read back what she told him in the disclosure we just edited. Quote the message from his viewpoint, not the private source.";
const BEFORE: &str = "Someone is listening.";
const AFTER: &str = "Switch to the spare channel.";
const WHEN: &str = "after the strike began";

#[derive(Clone, Copy)]
pub(crate) struct Host {
    pub start:
        fn(Arc<GraphAgent>, AgentRunRequest, MutationRun) -> (ChatRunHandle, WriteReportHandle),
    pub history: bool,
}

struct Session {
    host: Host,
    scripted: bool,
    runtime: Arc<LemonadeRuntime>,
    profile: LemonadeRuntimeProfile,
}

impl Host {
    pub(crate) async fn owned(self) -> Result<()> {
        let connection = Arc::new(LemonadeConnection::external(&std::env::var(
            "LEMONADE_URL",
        )?)?);
        let catalog = LemonadeServerCatalog::discover_with_connection(connection.clone()).await?;
        let selected = ModelSelector::new(&catalog, &Default::default(), &Default::default())
            .select_all_llm_models()
            .into_iter()
            .find(|m| m.model_id == MODEL && m.tool_capable)
            .context("missing tool-capable cached Gemma")?;
        let ProviderSlot::Chat(provider) = ProviderFactory::build_with_connection(
            &selected,
            Capability::TextGeneration,
            connection,
            1,
            &[],
        )
        .await?
        .provider
        else {
            anyhow::bail!("expected chat provider")
        };
        ensure!(provider.provider.model == MODEL);
        eprintln!(
            "owned registration={MODEL} checkpoint={} backend={:?}",
            selected.checkpoint, selected.backend
        );
        let session = Session {
            host: self,
            scripted: false,
            runtime: provider.runtime,
            profile: provider.profile,
        };
        session.compare().await
    }
}

fn check_projection(graph: &KnowledgeGraph, key: &EdgeKey, message: &str) -> Result<Value> {
    let page = json!(graph.viewpoint(Some(key.to), Some(key.from), 0, 16)?);
    let speech = page["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["kind"] == "speech")
        .collect::<Vec<_>>();
    eprintln!("Bren's projection: {speech:?}");
    ensure!(speech.iter().any(|r| r["message"] == message
        && r["when"] == WHEN
        && r["sender"]["id"] == json!(key.from)
        && r["recipient"]["id"] == json!(key.to)));
    ensure!(
        !page.to_string().contains("pocketed-bug")
            && !page.to_string().contains("Meridian listening device")
    );
    Ok(page)
}

impl Session {
    fn context(&self) -> ChatRunContext {
        ChatRunContext {
            profile: Some((self.runtime.clone(), self.profile.clone())),
            cancellation: Default::default(),
        }
    }

    async fn compare(&self) -> Result<()> {
        // Observe the admitted assistant window, not the catalog maximum.
        let probe = self.context().start_assistant(|sink| async move {
            Ok(sink.loaded_context().map(|size| size.to_string()))
        });
        let loaded = probe
            .completion
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        eprintln!("profile={:?} loaded={loaded:?}", self.profile);
        ensure!(
            loaded == Some(WINDOW.to_string()),
            "unmatched loaded window: {loaded:?}"
        );

        let dir = tempfile::tempdir()?;
        let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
        let bundle =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../defaults/example_data/asterion");
        let rules = SchemaIngestion::load_import_directory(&bundle.join("ontology"))?;
        let preview = graph.preview_imported_schemas(rules)?;
        let (_, stats) = pipeline::create_world(
            &graph,
            &preview,
            Some(&bundle.join("manifest.json")),
            &Default::default(),
        )
        .await?;
        stats?.context("Asterion not imported")?;
        let nodes = graph.get_all_objects()?;
        let mut edges = graph.get_all_edges()?;
        ensure!((nodes.len(), edges.len()) == (15, 36));
        let actor = |id: &str| {
            nodes
                .iter()
                .find(|n| n.id.to_string() == id)
                .context("missing actor")
        };
        let rhea = actor("7606784d-7172-44e0-996e-bebdb640227b")?;
        let bren = actor("bf30449f-d8bd-4231-9921-375b3f34218c")?;
        ensure!(rhea.name == "Rhea Olos" && bren.name == "Bren Kada");
        let source = rhea.properties["secrets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == "pocketed-bug")
            .context("missing secret")?;
        ensure!(
            source["fact"]
                .as_str()
                .unwrap()
                .contains("Meridian listening device in the union office")
        );
        let target = edges
            .iter_mut()
            .find(|e| {
                e.from == rhea.id
                    && e.to == bren.id
                    && e.edge_type.as_str() == "shared_with"
                    && e.to_anchor.is_none()
                    && e.from_anchor.as_deref() == Some(&EdgeAnchor::new("secrets", "pocketed-bug"))
            })
            .context("missing disclosure")?;
        let key = EdgeKey::from(&*target);
        ensure!(
            target.weight == 1. && json!(target.metadata) == json!({"message":BEFORE,"when":WHEN})
        );
        check_projection(&graph, &key, BEFORE)?;
        let (queue, _) = super::counting_embedding_queue();
        let agent = Arc::new(GraphAgent::new_with_connection(
            self.runtime.connection().clone(),
            graph.clone(),
            queue,
            None,
            "",
        )?);
        let lookup = self.turn(&agent, target, LOOKUP, vec![], false).await;
        target.metadata.insert("message".into(), AFTER.into());
        let edit = self.turn(&agent, target, EDIT, vec![], false).await;
        // Keep the RC-only follow-up out of both matched fresh measurements.
        let follow = if self.host.history
            && let Ok(answer) = &edit
        {
            Some(
                self.turn(
                    &agent,
                    target,
                    FOLLOW_UP,
                    vec![
                        HistoryMessage {
                            role: "user".into(),
                            content: EDIT.into(),
                        },
                        HistoryMessage {
                            role: "assistant".into(),
                            content: answer.clone(),
                        },
                    ],
                    false,
                )
                .await,
            )
        } else {
            eprintln!("history follow-up not run (not a continuation)");
            None
        };
        let stop = self.turn(&agent, target, LOOKUP, vec![], true).await;
        drop(agent);
        drop(graph);
        let reopened = KnowledgeGraph::new(dir.path())?;
        let actual = reopened.get_all_objects()?;
        let persisted = reopened.get_all_edges()?;
        eprintln!(
            "reopened disclosure={:?}",
            persisted.iter().find(|e| EdgeKey::from(*e) == key)
        );
        check_projection(&reopened, &key, AFTER)?;
        ensure!(
            actual.len() == nodes.len()
                && nodes.iter().all(|n| actual.contains(n))
                && persisted.len() == edges.len()
                && edges.iter().all(|e| persisted.contains(e)),
            "expected exactly the message change"
        );
        lookup?;
        edit?;
        follow.transpose()?;
        stop?;
        Ok(())
    }

    async fn turn(
        &self,
        agent: &GraphAgent,
        target: &Edge,
        prompt: &str,
        history: Vec<HistoryMessage>,
        stop: bool,
    ) -> Result<String> {
        let editing = prompt == EDIT;
        let expected = target.metadata["message"].as_str();
        let reads = Reads::default();
        let mut agent = agent.clone();
        agent.asterion_reads = Some(reads.clone());
        let agent = Arc::new(agent);
        let params = AgentParams {
            assistant_mode: AssistantMode::Code,
            temperature: Some(0.),
            seed: Some(42),
            max_tokens: Some(4096),
            budget: AgentBudgetConfig::default().reconcile(WINDOW)?,
            ..Default::default()
        };
        eprintln!(
            "prompt={prompt:?} history={} stop={stop} reasoning=disabled params={params:?}",
            history.len()
        );
        let request = AgentRunRequest {
            model_id: self.profile.model_id.clone(),
            prompt: prompt.into(),
            history,
            params,
            reasoning: ReasoningPolicy::Disabled,
            context: self.context(),
        };
        let binding = agent.graph.begin_mutation_run(None, editing)?;
        let started = Instant::now();
        let (mut run, report) = (self.host.start)(agent.clone(), request, binding);
        let mut last = started;
        let mut usage = 0;
        let mut calls = Vec::new();
        let mut results = Vec::new();
        let mut model_calls = None;
        let mut tool_batches = 0;
        let mut in_batch = false;
        let mut streamed = String::new();
        let mut answer_start = 0;
        let mut stopped = None;
        while let Some(event) = run.events.recv().await {
            match event {
                ChatEvent::Usage(u) => {
                    let now = Instant::now();
                    usage += 1;
                    // Intervals include intervening script work, not just model service.
                    eprintln!(
                        "usage #{usage} {u:?} interval={:?} elapsed={:?}",
                        now - last,
                        now - started
                    );
                    last = now;
                }
                // Pi publishes all starts for one response before its results.
                // Rig also reports the actual number of calls at completion.
                ChatEvent::ToolCallStart {
                    internal_id,
                    name,
                    args_display,
                } => {
                    eprintln!("start {internal_id} {name} args={args_display}");
                    // Text alongside a tool call belongs to that intermediate
                    // response, not the answer to carry into the next turn.
                    answer_start = streamed.len();
                    calls.push(internal_id);
                    if !in_batch {
                        tool_batches += 1;
                        in_batch = true;
                    }
                }
                ChatEvent::ToolResult {
                    internal_id,
                    content,
                } => {
                    in_batch = false;
                    eprintln!(
                        "result {internal_id} elapsed={:?} {content}",
                        started.elapsed()
                    );
                    ensure!(
                        calls.get(results.len()) == Some(&internal_id),
                        "out-of-order result {internal_id} for {calls:?}"
                    );
                    results.push(serde_json::from_str(&content).unwrap_or(Value::String(content)));
                    if stop && stopped.is_none() {
                        stopped = Some(Instant::now());
                        run.cancellation.cancel();
                    }
                }
                ChatEvent::TextDelta(text) => streamed.push_str(&text),
                ChatEvent::AgentDiagnostics(d) => {
                    model_calls = Some(d.model_calls);
                }
                _ => (),
            }
        }
        let outcome = run.completion.await;
        let elapsed = started.elapsed();
        let stop_latency = stopped.map(|t| t.elapsed());
        let attempts = report.resolve();
        eprintln!(
            "elapsed={elapsed:?} usage_reports={usage} outcome={outcome:?} attempts={attempts:?}"
        );
        if stop {
            ensure!(
                matches!(
                    outcome,
                    Err(ChatRunError::Interrupted(InferenceError::Cancelled))
                ) && usage == 1
                    && results.len() == 1
                    && results[0]["value"].is_string()
                    && streamed.is_empty()
                    && attempts.is_empty()
            );
            eprintln!(
                "Stop acknowledged in {:?}",
                stop_latency.context("Stop not requested")?
            );
            return Ok(streamed);
        }
        let answer = &streamed[answer_start..];
        eprintln!(
            "narration={:?} answer={answer:?}",
            &streamed[..answer_start]
        );
        ensure!(
            matches!(&outcome, Ok(Some(text)) if text == answer),
            "{outcome:?}"
        );
        ensure!(
            usage >= 2 && usage == model_calls.unwrap_or(tool_batches + 1),
            "usage reports={usage} model_calls={model_calls:?} tool batches={tool_batches}"
        );
        ensure!(
            answer.contains(expected),
            "missing message in final answer: {answer}"
        );
        let visible = streamed.to_lowercase();
        ensure!(
            !["meridian", "listening device", "union office"]
                .iter()
                .any(|s| visible.contains(s)),
            "private source in stream: {streamed}"
        );
        let page = check_projection(&agent.graph, &EdgeKey::from(target), expected)?;
        reads.check(target, &page, prompt != FOLLOW_UP)?;
        if self.scripted {
            // Only the scripted provider promises this exact return shape.
            // Live scripts may return compact summaries; claims aren't reads.
            let result: Value = serde_json::from_str(
                results.last().context("missing script")?["value"]
                    .as_str()
                    .context("missing scripted readback")?,
            )?;
            ensure!(
                result == json!({"metadata":target.metadata, "page":page}),
                "incorrect scripted readback"
            );
        }
        if editing {
            ensure!(answer.contains(WHEN));
            check_edit(&attempts, &results, target)?;
        } else {
            ensure!(attempts.is_empty());
        }
        Ok(answer.to_owned())
    }
}

fn check_edit(attempts: &[WriteAttempt], results: &[Value], target: &Edge) -> Result<()> {
    let saved = attempts
        .iter()
        .filter(|a| matches!(a.status, WriteStatus::Saved { .. }))
        .collect::<Vec<_>>();
    let [
        WriteAttempt {
            operation: WriteOperation::UpdateLink,
            script_call: Some(_),
            status:
                WriteStatus::Saved {
                    node,
                    edges,
                    operation_id,
                    replayed: Some(false),
                },
        },
    ] = saved.as_slice()
    else {
        anyhow::bail!("expected one saved update")
    };
    let [key] = edges.as_slice() else {
        anyhow::bail!("expected a keyed receipt")
    };
    ensure!(*node == target.from && *key == EdgeKey::from(target));
    let receipt =
        json!({"operation_id":operation_id,"node_id":node,"edges":edges,"replayed":false});
    ensure!(
        results.iter().any(|r| r["committed"] == json!([receipt])),
        "missing delivered receipt"
    );
    Ok(())
}
