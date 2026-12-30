use super::{
    transport::{Snapshot, drive},
    *,
};
use crate::AgentParams;
use tokio::{
    sync::{mpsc, oneshot},
    time::{Duration, Instant, timeout_at},
};
use u_forge_core::{
    AgentBudgetConfig, KnowledgeGraph, ReasoningPolicy,
    lemonade::{
        Capability, ChatEvent, ChatRunContext, ChatRunError, ChatRunHandle,
        CoordinatedChatProvider, LemonadeConnection, LemonadeServerCatalog, ModelSelector,
        ProviderFactory, ProviderSlot,
    },
    queue::CancellationToken,
};

const MODEL: &str = "Gemma-4-E4B-it-GGUF";

#[cfg(target_arch = "x86_64")]
pub(super) const ASTERION: crate::tests::ordinary::asterion::Host =
    crate::tests::ordinary::asterion::Host {
        start: |agent, request, run| agent.start_bound_reported(request, None, run),
        history: true,
    };

#[cfg(target_arch = "x86_64")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "make test-owned-pi-asterion starts the private Lemonade fixture"]
async fn asterion_via_provider_factory() -> Result<()> {
    ASTERION.owned().await
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "make test-owned-pi PI_CASE=chat_mode_via_provider_factory"]
async fn chat_mode_via_provider_factory() -> Result<()> {
    use u_forge_core::{
        ChatDevice, ChunkType, EmbeddingTarget, ObjectBuilder, ingest::embed_all_chunks,
        lemonade::model_fixture,
    };
    let connection = model_fixture::owned_connection()
        .await
        .context("owned fixture required")?;
    let catalog = LemonadeServerCatalog::discover_with_connection(connection.clone()).await?;
    let selected = ModelSelector::new(&catalog, &Default::default(), &Default::default())
        .chat_picker_models(&ChatDevice::Cpu)
        .into_iter()
        .find(|m| m.model_id == MODEL && m.backend.as_deref() == Some("cpu"))
        .context("requires cached Gemma and installed llama.cpp CPU backend")?;
    let (embedding, queue, trace) = model_fixture::standard_embeddings(connection.clone())
        .await?
        .context("requires cached Standard CPU EmbeddingGemma")?;
    let dir = tempfile::tempdir()?;
    let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
    let register = ObjectBuilder::location("Harbor register".into()).add_to_graph(&graph)?;
    let crew = ObjectBuilder::location("Crew quarters".into()).add_to_graph(&graph)?;
    graph.add_text_chunk(register, "The Grey Gull is still tied up at Berth Six. Ask the harbor master why before selling tickets.".into(), ChunkType::UserNote)?;
    graph.add_text_chunk(
        crew,
        "The baron owes the ferrymen three months’ pay. They refuse to sail.".into(),
        ChunkType::UserNote,
    )?;
    embed_all_chunks(&graph, &queue, EmbeddingTarget::Standard).await?;
    trace.take();
    let limits = selected.reconcile_chat_limits(512, 512)?;
    let ProviderSlot::Chat(provider) = ProviderFactory::build_with_connection(
        &selected,
        Capability::TextGeneration,
        connection.clone(),
        1,
        &[],
    )
    .await?
    .provider
    else {
        anyhow::bail!("expected chat provider")
    };
    let agent = crate::GraphAgent::new_with_connection(
        connection,
        graph,
        Arc::new(queue),
        None,
        "Answer briefly.",
    )?;
    let mut run = Arc::new(agent).start_with_provider(
        crate::AgentRunRequest {
            model_id: selected.model_id.clone(),
            history: vec![],
            prompt: "Why is the Grey Gull still tied up?".into(),
            reasoning: ReasoningPolicy::Disabled,
            params: AgentParams {
                assistant_mode: AssistantMode::Chat,
                max_tokens: Some(limits.direct_generation as u64),
                budget: AgentBudgetConfig::default().reconcile(limits.context)?,
                ..Default::default()
            },
            context: ChatRunContext {
                profile: Some((provider.runtime.clone(), provider.profile.clone())),
                cancellation: Default::default(),
            },
        },
        Some(provider.provider.clone()),
    );
    let mut supplied = false;
    let mut deltas = 0;
    let mut calls = 0;
    while let Some(event) = run.events.recv().await {
        match event {
            ChatEvent::ContextUsed(context) => {
                eprintln!(
                    "CPU {embedding} → {MODEL}: {}; {} excerpts",
                    context.coverage,
                    context.excerpts.len()
                );
                ensure!(
                    context
                        .excerpts
                        .iter()
                        .any(|e| e.id == crew && e.signal.contains("Meaning"))
                );
                ensure!(
                    context
                        .excerpts
                        .iter()
                        .any(|e| e.id == register && e.signal.contains("Words"))
                );
                supplied = true;
            }
            ChatEvent::TextDelta(text) if !text.is_empty() => {
                ensure!(supplied);
                deltas += 1;
            }
            ChatEvent::AgentDiagnostics(stats) => calls = stats.model_calls,
            ChatEvent::ToolCallStart { .. } | ChatEvent::ToolResult { .. } => {
                anyhow::bail!("unexpected tool")
            }
            _ => {}
        }
    }
    run.completion
        .await
        .map_err(|error| anyhow::anyhow!("{error:?}"))?;
    let measurements = trace.take();
    eprintln!(
        "CPU retrieval batches {:?}; {calls} Pi answer call(s), {deltas} text deltas",
        measurements.request_items
    );
    ensure!(measurements.calls.iter().any(|c| c.succeeded && !c.bulk));
    ensure!(deltas > 0 && calls == 1);
    Ok(())
}

enum Pause {
    FirstDelta(oneshot::Sender<()>),
    Nested(mpsc::Sender<tokio_util::sync::CancellationToken>),
}

fn start(
    provider: &CoordinatedChatProvider,
    graph: Arc<KnowledgeGraph>,
    params: AgentParams,
    pause: Option<Pause>,
) -> ChatRunHandle {
    let snapshot = Snapshot {
        evidence: None,
        history: vec![],
        model: provider.provider.model.clone(),
        params,
        reasoning: ReasoningPolicy::Disabled,
        ontology: graph.ontology(),
        prompt: format!(
            "Search for coral by calling codemode once with action execute and this JavaScript code: {SCRIPT} Then answer with only the location name from the result."
        ),
    };
    let cancellation = CancellationToken::new();
    let mut tool = read::Search::new(graph, snapshot.params.assistant_mode, cancellation.clone());
    let first_delta = match pause {
        Some(Pause::FirstDelta(ready)) => Some(ready),
        Some(Pause::Nested(tx)) => {
            tool.pause = Some(tx);
            None
        }
        None => None,
    };
    let connection = provider.runtime.connection().clone();
    let selected = provider.provider.clone();
    ChatRunContext {
        profile: Some((provider.runtime.clone(), provider.profile.clone())),
        cancellation,
    }
    .start_assistant(move |mut sink| async move {
        if sink.loaded_context().is_none() {
            return Err(ChatRunError::Incomplete("missing loaded context"));
        }
        let chat = sink
            .agent_chat(connection, &snapshot.model)
            .await
            .map_err(|e| ChatRunError::Runtime(format!("{e:#}")))?;
        drive(
            snapshot,
            chat.with_provider(&selected),
            first_delta,
            sink,
            Arc::new(tool),
        )
        .await
        .map(Some)
        .map_err(|e| ChatRunError::Agent(format!("{e:#}")))
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "make test-owned-pi starts the private Lemonade fixture and builds native Code Mode"]
async fn embedded_read_via_provider_factory() -> Result<()> {
    let connection = Arc::new(LemonadeConnection::external(&std::env::var(
        "LEMONADE_URL",
    )?)?);
    let catalog = LemonadeServerCatalog::discover_with_connection(connection.clone()).await?;
    let selected = ModelSelector::new(&catalog, &Default::default(), &Default::default())
        .select_all_llm_models()
        .into_iter()
        .find(|m| m.model_id == MODEL)
        .context("cached test Gemma not selected")?;
    ensure!(selected.tool_capable, "selected registration lacks tools");
    let limits = selected.reconcile_chat_limits(256, 512)?;
    eprintln!(
        "selected={} backend={:?} context={}",
        selected.model_id, selected.backend, limits.context
    );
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
    let params = AgentParams {
        assistant_mode: AssistantMode::Code,
        system_prompt: Some("Use native JavaScript to read the world. After the tool returns, answer directly using the evidence.".into()),
        temperature: Some(0.), seed: Some(42), max_tokens: Some(limits.agent_generation as u64),
        budget: AgentBudgetConfig::default().reconcile(limits.context)?, ..Default::default()
    };
    let (_dir, graph) = world()?;
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        let fresh = || start(&provider, graph.clone(), params.clone(), None);
        let (ready, published) = oneshot::channel();
        let mut generating = start(
            &provider,
            graph.clone(),
            params.clone(),
            Some(Pause::FirstDelta(ready)),
        );
        published
            .await
            .context("producer did not pause after first answer delta")?;
        while let Some(event) = generating.events.recv().await {
            if let ChatEvent::TextDelta(text) = event {
                eprintln!("Stop during streaming answer at {text:?}");
                generating.cancellation.cancel();
                break;
            }
        }
        interrupted(generating).await?;
        answer(fresh()).await?;

        let code = plugin(Path::new(&std::env::var("UFORGE_TEST_PI_PLUGIN")?))?;
        let schema = code.schema().parameters.as_value();
        let (tx, mut rx) = mpsc::channel(1);
        // Start the clock before even the model request. The plugin's deadline
        // starts later, at execution, and includes discovery and the child read.
        let started = Instant::now();
        let mut nested = start(
            &provider,
            graph.clone(),
            params.clone(),
            Some(Pause::Nested(tx)),
        );
        let child = rx.recv().await.context("nested search never ran")?;
        let mut script_timeout = None;
        while let Ok(event) = nested.events.try_recv() {
            match event {
                ChatEvent::ToolCallStart {
                    name, args_display, ..
                } => {
                    ensure!(
                        name == "run_js" && script_timeout.is_none(),
                        "expected one native execution"
                    );
                    let args: Value = serde_json::from_str(&args_display)?;
                    ensure!(args["code"].is_string());
                    let ms = args
                        .get("timeoutMs")
                        .unwrap_or(&schema["properties"]["timeoutMs"]["default"])
                        .as_u64()
                        .context("missing native script deadline")?;
                    script_timeout = Some(Duration::from_millis(ms));
                }
                ChatEvent::ToolResult { .. } | ChatEvent::TextDelta(_) => {
                    anyhow::bail!("unexpected delivery before nested Stop")
                }
                _ => (),
            }
        }
        let deadline = script_timeout.context("missing native call")?;
        let ack_by = started + deadline / 2;
        ensure!(!child.is_cancelled());
        nested.cancellation.cancel();
        timeout_at(ack_by, child.cancelled())
            .await
            .context("nested Stop did not reach Pi before half the script deadline")?;
        ensure!(Instant::now() < ack_by, "late nested cancellation");
        eprintln!(
            "Nested Stop acknowledged after {:?} from admission start; script timeout {deadline:?}",
            started.elapsed()
        );
        interrupted(nested).await?;
        answer(fresh()).await
    })
    .await?
}

pub(super) async fn interrupted(mut run: ChatRunHandle) -> Result<()> {
    let outcome = run.completion.await;
    ensure!(
        matches!(
            outcome,
            Err(ChatRunError::Interrupted(
                u_forge_core::queue::InferenceError::Cancelled
            ))
        ),
        "{outcome:?}"
    );
    while let Some(event) = run.events.recv().await {
        ensure!(
            !matches!(
                event,
                ChatEvent::ToolResult { .. } | ChatEvent::TextDelta(_)
            ),
            "late event {event:?}"
        );
    }
    Ok(())
}

async fn answer(mut run: ChatRunHandle) -> Result<()> {
    let mut calls = 0;
    let mut call_id = None;
    let mut evidence = false;
    let mut streamed = String::new();
    while let Some(event) = run.events.recv().await {
        eprintln!("{event:?}");
        match event {
            ChatEvent::Usage(_) => calls += 1,
            ChatEvent::ToolCallStart {
                internal_id, name, ..
            } => {
                ensure!(name == "run_js");
                call_id = Some(internal_id);
            }
            ChatEvent::ToolResult {
                internal_id,
                content,
            } => {
                ensure!(call_id.as_ref() == Some(&internal_id));
                evidence |= content.contains(LOCATION);
            }
            ChatEvent::TextDelta(delta) => {
                ensure!(evidence, "answer before nested graph result");
                streamed.push_str(&delta);
            }
            _ => (),
        }
    }
    let outcome = run.completion.await;
    ensure!(
        matches!(&outcome, Ok(Some(text)) if text.contains(LOCATION) && text == &streamed),
        "{outcome:?}"
    );
    ensure!(
        calls >= 2,
        "expected reported usage for the read and continuation"
    );
    Ok(())
}
