//! Exercises the same private launcher and typed routes as the desktop.
use super::*;
use std::{panic::AssertUnwindSafe, time::Duration};

use crate::{
    ChunkType, EmbeddingTarget, ObjectBuilder, embed_all_chunks_with_cancellation,
    lemonade::{ChatEvent, ChatMessage, LemonadeHttpClient, owned_native::test_fixture::Paused},
    routing_activation::RoutingPhase,
    search::SearchCaller,
};
use futures::FutureExt;
use tokio::time::timeout;

const EMBEDDING: &str = "ggml-org/embeddinggemma-300M-GGUF";
const DEADLINE: Duration = Duration::from_secs(90);

#[tokio::test]
#[ignore = "run make test-desktop-cpu-embedding with verified cached inputs"]
async fn desktop_native_cpu_embedding_joint_drain() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("u-forge.toml");
    let original = format!(
        "manual_routing_preference = 'performance'\n[chat]\npreferred_device = 'cpu'\n[chat.cpu]\nmodel = '{MODEL}'\n[embedding]\nnative_cpu_standard_model = '{EMBEDDING}'\n[embedding.standard]\nllamacpp_device = 'cpu'\n"
    );
    fs::write(&profile, &original).unwrap();
    let mut config = AppConfig::load(&profile).unwrap();
    config.storage.db_path = root.path().join("db");
    let graph = Arc::new(KnowledgeGraph::with_storage_config(&config.storage).unwrap());
    let node = ObjectBuilder::location("Harbor".into())
        .add_to_graph(&graph)
        .unwrap();
    for i in 0..33 {
        graph
            .add_text_chunk(node, format!("Tidebeacon on pier {i}"), ChunkType::UserNote)
            .unwrap();
    }
    let cpu = CpuChat::launch_for_graph(&config, graph.clone(), CancellationToken::new())
        .await
        .unwrap();
    let run = AssertUnwindSafe(timeout(
        DEADLINE,
        exercise(&cpu, &graph, &profile, &original),
    ))
    .catch_unwind()
    .await;
    cpu.shutdown().await.unwrap();
    let (queue, snapshot) = match run {
        Ok(result) => result.unwrap(),
        Err(panic) => std::panic::resume_unwind(panic),
    };
    drop(cpu);
    // Send through the weighted worker, not just the per-search shortcut.
    // This also gives the spawned session Drop fallback a chance to run.
    assert!(matches!(
        timeout(
            Duration::from_secs(2),
            queue.embed("stale after retirement")
        )
        .await
        .unwrap(),
        Err(InferenceError::FabricUncertain)
    ));
    assert!(
        !snapshot.exists(),
        "the confirmed retired snapshot survived with the old queue and executor still alive"
    );
    assert!(queue.embedding_space().is_some());
}

async fn exercise(
    cpu: &CpuChat,
    graph: &Arc<KnowledgeGraph>,
    profile: &Path,
    original: &str,
) -> (InferenceQueue, PathBuf) {
    let before = graph.search_chunks_fts("tidebeacon", 64).unwrap();
    assert_eq!(before.len(), 33);
    let queue = cpu
        .standard_embeddings()
        .unwrap()
        .expect("the pinned lane must qualify");
    let mut status = cpu.changes().unwrap();
    let connection = cpu.inner.launcher.connection();
    let health = LemonadeHttpClient::fresh_direct_hop(connection.clone())
        .unwrap()
        .get_json::<serde_json::Value>("/health")
        .await
        .unwrap();
    let backend = |model| {
        let row = health["all_models_loaded"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["model_name"] == model)
            .expect("both typed routes are resident in the same launcher");
        assert_eq!(row["device"], "cpu");
        (
            row["pid"].as_u64().unwrap() as u32,
            reqwest::Url::parse(row["backend_url"].as_str().unwrap())
                .unwrap()
                .port()
                .unwrap(),
        )
    };
    let (chat_pid, chat_port) = backend(MODEL);
    let (embed_pid, embed_port) = backend(EMBEDDING);
    assert_ne!(chat_pid, embed_pid);
    let snapshot = cpu.inner.launcher.data_root().parent().unwrap().to_owned();
    let router_binary = snapshot.join("runtime/lemond");
    assert!(router_binary.is_file());
    let router = cpu.inner.launcher.owned_router_pid().unwrap();
    let request = || ChatRequest::new(vec![ChatMessage::user("Say hello.")]).with_max_tokens(20);

    let pause = Paused::new(embed_pid, router);
    pause.wait_stopped(embed_pid).await;
    let cancellation = CancellationToken::new();
    let mut sweep = tokio::spawn({
        let (graph, queue, cancellation) = (graph.clone(), queue.clone(), cancellation.clone());
        async move {
            embed_all_chunks_with_cancellation(
                &graph,
                &queue,
                EmbeddingTarget::Standard,
                cancellation,
            )
            .await
        }
    });
    tokio::select! {
        _ = pause.wait_for_queued_request(embed_pid, embed_port) => {}
        ended = &mut sweep => panic!("sweep ended before reaching the private child: {ended:?}"),
        _ = tokio::time::sleep(Duration::from_secs(10)) => panic!("did not observe an active batch on the private child"),
    }
    assert!(matches!(
        cpu.start_run(request(), CancellationToken::new()),
        Err(InferenceError::FabricBusy)
    ));
    assert!(matches!(
        queue
            .submit_search_embedding("tidebeacon", CancellationToken::new(), SearchCaller::User)
            .await,
        Err(InferenceError::FabricBusy)
    ));
    cpu.request_mode(RoutingMode::PowerSaver);
    assert_eq!(status.borrow().phase, RoutingPhase::Draining);
    cancellation.supersede();
    let error = timeout(Duration::from_secs(2), sweep)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<InferenceError>(),
        Some(InferenceError::Superseded)
    ));
    assert_eq!(
        status.borrow().phase,
        RoutingPhase::Draining,
        "logical cancellation is not a trusted drain"
    );
    assert!(
        router_binary.is_file(),
        "the active transport still needs its evidence"
    );
    assert_eq!(fs::read_to_string(profile).unwrap(), original);
    assert_eq!(graph.get_stats().unwrap().embedded_count, 0);
    assert_eq!(graph.search_chunks_fts("tidebeacon", 64).unwrap(), before);
    drop(pause);
    timeout(
        Duration::from_secs(10),
        status.wait_for(|s| {
            s.effective()
                .is_some_and(|mode| mode.mode == RoutingMode::PowerSaver)
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        graph.get_stats().unwrap().embedded_count,
        0,
        "late terminal may not publish vectors"
    );

    // The reverse contention is also real: the active chat child holds the
    // slot when a user query tries it; bulk waits (without a POST) then runs.
    let pause = Paused::new(chat_pid, router);
    pause.wait_stopped(chat_pid).await;
    let mut run = cpu.start_run(request(), CancellationToken::new()).unwrap();
    timeout(
        Duration::from_secs(10),
        pause.wait_for_queued_request(chat_pid, chat_port),
    )
    .await
    .unwrap();
    assert!(matches!(
        queue
            .submit_search_embedding("during chat", CancellationToken::new(), SearchCaller::User)
            .await,
        Err(InferenceError::FabricBusy)
    ));
    let sweep = embed_all_chunks_with_cancellation(
        graph,
        &queue,
        EmbeddingTarget::Standard,
        CancellationToken::new(),
    );
    tokio::pin!(sweep);
    assert!(futures::poll!(sweep.as_mut()).is_pending());
    assert_eq!(graph.get_stats().unwrap().embedded_count, 0);
    drop(pause);
    let mut content = false;
    while let Some(event) = run.events.recv().await {
        content |= matches!(event, ChatEvent::TextDelta(delta) if !delta.trim().is_empty());
    }
    assert!(matches!(run.completion.await, Ok(None)) && content);
    let result = sweep.await.unwrap();
    assert_eq!(result.stored, 33);
    assert_eq!(
        queue.stats().counters.succeeded,
        2,
        "exactly a 32-input batch and one tail"
    );
    let vector = queue
        .submit_search_embedding("tidebeacon", CancellationToken::new(), SearchCaller::User)
        .await
        .unwrap();
    assert!(
        !graph
            .search_chunks_semantic(queue.embedding_space().unwrap(), &vector, 3)
            .unwrap()
            .is_empty()
    );
    assert_eq!(graph.search_chunks_fts("tidebeacon", 64).unwrap(), before);

    // Force a distinct cancelled search to exceed the drain bound. Only
    // retiring this exact native tree may discharge its physical fence.
    let pause = Paused::new(embed_pid, router);
    pause.wait_stopped(embed_pid).await;
    let search =
        queue.submit_search_embedding("held search", CancellationToken::new(), SearchCaller::User);
    timeout(
        Duration::from_secs(10),
        pause.wait_for_queued_request(embed_pid, embed_port),
    )
    .await
    .unwrap();
    search.cancel();
    assert!(matches!(search.await, Err(InferenceError::Cancelled)));
    timeout(
        Duration::from_secs(10),
        status.wait_for(|s| s.phase == RoutingPhase::RecoveryRequired),
    )
    .await
    .unwrap()
    .unwrap();
    let fabric = connection.serving_admission();
    assert!(cpu.inner.launcher.has_fenced_native_attempt());
    assert!(
        router_binary.is_file(),
        "a fenced attempt still needs its evidence"
    );
    assert!(matches!(
        fabric
            .owner()
            .admit_exclusive(fabric.claim(), &CancellationToken::new())
            .await,
        Err(InferenceError::FabricUncertain)
    ));
    drop(pause);
    assert!(
        cpu.inner.launcher.has_fenced_native_attempt(),
        "resuming the child is not recovery evidence"
    );
    cpu.shutdown().await.unwrap();
    for pid in [router, chat_pid, embed_pid] {
        assert!(!Path::new(&format!("/proc/{pid}")).exists());
    }
    assert!(
        fabric
            .owner()
            .admit_exclusive(fabric.claim(), &CancellationToken::new())
            .await
            .is_ok()
    );
    assert!(matches!(
        queue
            .submit_search_embedding(
                "stale after retirement",
                CancellationToken::new(),
                SearchCaller::User
            )
            .await,
        Err(InferenceError::FabricUncertain)
    ));
    assert_eq!(graph.get_stats().unwrap().embedded_count, 33);
    assert_eq!(graph.search_chunks_fts("tidebeacon", 64).unwrap(), before);
    (queue.clone(), snapshot)
}
