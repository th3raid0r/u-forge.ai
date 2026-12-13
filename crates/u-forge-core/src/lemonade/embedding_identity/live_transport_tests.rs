//! Private pinned proof, run by make test-owned-embedding.

use std::{io::Write, time::Duration};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    time::timeout,
};

use super::*;
use crate::{
    ChunkType, EMBEDDING_DIMENSIONS, EmbeddingProvider, EmbeddingTarget, KnowledgeGraph,
    ObjectBuilder,
    config::StorageConfig,
    lemonade::{
        EmbeddedLemonade, LemonadeServerCatalog, QualityTier, SelectedModel,
        embedding::admitted::AdmittedEmbedding,
        listener::loopback_listener,
        owned_http::{Credential, PreparedRequest},
        owned_native::{OwnedNative, test_fixture::Paused},
        serving_admission::SHARED_OWNER_TEST,
        unload_model_with_connection,
    },
    queue::{
        CancellationToken, InferenceError, InferenceQueue, InferenceQueueBuilder, TimeoutClass,
    },
    search::SearchCaller,
};

const MODEL: &str = "ggml-org/embeddinggemma-300M-GGUF";

async fn launch() -> Arc<EmbeddedLemonade> {
    let binary = PathBuf::from(std::env::var_os("UFORGE_EMBEDDING_PROOF_LEMOND").unwrap());
    let cache = PathBuf::from(std::env::var_os("UFORGE_EMBEDDING_PROOF_CACHE").unwrap());
    let websocket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let reservation = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = reservation.local_addr().unwrap().port();
    fs::write(
        cache.join("config.json"),
        json!({
            "host": "127.0.0.1", "broadcast": false, "offline": true,
            "no_fetch_executables": true,
            "websocket_port": websocket.local_addr().unwrap().port(),
            "models_dir": cache.join("models"), "telemetry": {"enabled": false},
        })
        .to_string(),
    )
    .unwrap();
    drop((reservation, websocket));
    EmbeddedLemonade::launch_from(binary, cache, [port], Default::default())
        .await
        .unwrap()
}

async fn wrong_router_cannot_receive_credentials(http: &OwnedHttp, selected: &SelectedModel) {
    let decoy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = decoy.local_addr().unwrap();
    let wrong = Arc::new(
        LemonadeConnection::with_credentials(
            &format!("http://{addr}/v1"),
            LemonadeOwnership::Embedded,
            Some("discardable-fixture-inference".into()),
            Some("discardable-fixture-admin".into()),
            Default::default(),
        )
        .unwrap()
        .with_owned_router_pid(Some(http.router.pid())),
    );
    let error = loopback_listener(http.router.pid(), addr.port()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("not held by the executing process"),
        "{error:#}"
    );

    // Prime the legacy client's pool at that address with dummy authority.
    // Staged preflight, load and probe must never use this existing socket
    // or open a new credentialed connection to this listener.
    let legacy = LemonadeHttpClient::from_connection(wrong.clone());
    let (mut pooled, _) = tokio::join!(
        async {
            let (stream, _) = decoy.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            loop {
                let mut line = String::new();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                .await
                .unwrap();
            stream
        },
        async { legacy.get_json::<Value>("/models").await.unwrap() }
    );

    assert!(OwnedHttp::new(http.router.clone(), wrong.clone()).is_err());
    assert!(matches!(
        AdmittedEmbedding::activate(
            http.router.launcher.clone(),
            wrong.clone(),
            selected,
            EMBEDDING_DIMENSIONS,
            &CancellationToken::new(),
        )
        .await,
        Err(InferenceError::CapabilityUnavailable { .. })
    ));
    let error = PreparedRequest::connect(
        &wrong,
        Some(&http.router),
        hyper::Method::GET,
        "/health",
        Vec::new(),
        Credential::Inference,
    )
    .await
    .err()
    .unwrap();
    assert!(
        error.to_string().contains("unexpected owned HTTP peer"),
        "{error:#}"
    );
    let mut byte = [0; 1];
    assert!(
        timeout(Duration::from_millis(60), pooled.read(&mut byte))
            .await
            .is_err()
    );
    assert!(
        timeout(Duration::from_millis(60), decoy.accept())
            .await
            .is_err()
    );

    // Even identical credentials and a true PID cannot mint the exact
    // launcher capability. Admin authority alone is not an inference key.
    let real = http.router.launcher.connection();
    for inference in [real.api_key().map(str::to_owned), None] {
        let missing = inference.is_none();
        let forged = Arc::new(
            LemonadeConnection::with_credentials(
                real.api_base(),
                LemonadeOwnership::Embedded,
                inference,
                real.admin_api_key().map(str::to_owned),
                real.timeouts(),
            )
            .unwrap()
            .with_owned_router_pid(Some(http.router.pid())),
        );
        assert!(OwnedHttp::new(http.router.clone(), forged.clone()).is_err());
        if missing {
            assert!(Credential::Inference.key(&forged).is_err());
            assert!(Credential::Admin.key(&forged).is_ok());
        }
    }
}

async fn exercise(launcher: Arc<EmbeddedLemonade>) {
    let connection = launcher.connection();
    let router = Arc::new(OwnedNative::attest(launcher.clone()).await.unwrap());
    let http = Arc::new(OwnedHttp::new(router, connection.clone()).unwrap());
    let catalog = LemonadeServerCatalog::discover_with_connection(connection.clone())
        .await
        .unwrap();
    let model = catalog
        .models
        .iter()
        .find(|model| model.downloaded && model.id == MODEL && model.recipe == "llamacpp")
        .expect("private cached EmbeddingGemma must be installed");
    assert!(catalog.has_installed_backend("llamacpp", "cpu"));
    let opts = ModelLoadOptions {
        ctx_size: Some(2048),
        llamacpp_backend: Some("cpu".into()),
        ..Default::default()
    };
    let selected = SelectedModel {
        model_id: model.id.clone(),
        recipe: model.recipe.clone(),
        checkpoint: model.checkpoint.clone(),
        backend: Some("cpu".into()),
        quality_tier: QualityTier::Standard,
        load_opts: opts.clone(),
        max_context_window: None,
        tool_capable: false,
        reasoning_capable: false,
        diagnostics: vec![],
    };
    wrong_router_cannot_receive_credentials(&http, &selected).await;

    let token = CancellationToken::new();
    let provider = AdmittedEmbedding::activate(
        launcher.clone(),
        connection.clone(),
        &selected,
        EMBEDDING_DIMENSIONS,
        &token,
    )
    .await
    .unwrap();
    let space = provider.embedding_space().unwrap();
    let queue =
        InferenceQueueBuilder::admitted_embedding_lane("standard".into(), 100, provider.clone());
    let text = "A harbor shines beside the reef";
    let before = queue
        .submit_search_embedding(text, token.clone(), SearchCaller::User)
        .await
        .unwrap();
    assert_eq!(before.len(), EMBEDDING_DIMENSIONS);

    let identity = EmbeddingIdentity::attest_staged(
        connection.clone(),
        MODEL,
        EMBEDDING_DIMENSIONS,
        opts.clone(),
        http.clone(),
    )
    .await
    .unwrap();
    let stale = identity.resident().await.unwrap().unwrap();
    let mut wrong_child = stale.backend.clone();
    wrong_child.backend_url = connection.api_base().into();
    let wrong = attest_staged_child(&http, &wrong_child)
        .await
        .err()
        .unwrap();
    assert!(
        wrong
            .to_string()
            .contains("not held by the executing process"),
        "{wrong:#}"
    );

    // Evict the exact child. A stale saved pin must not certify a terminal
    // or authorize output, and user search must not activate a replacement.
    unload_model_with_connection(connection.clone(), MODEL)
        .await
        .unwrap();
    assert!(identity.check_staged(&stale).is_err());
    assert!(identity.confirm(&stale).await.is_err());
    assert!(matches!(
        queue
            .submit_search_embedding(text, token.clone(), SearchCaller::User)
            .await,
        Err(InferenceError::CapabilityUnavailable { .. })
    ));
    assert!(identity.resident().await.unwrap().is_none());

    let vectors = queue
        .embed_bulk_with_cancellation((0..33).map(|_| text.to_string()), token)
        .await
        .unwrap();
    assert_eq!(vectors.len(), 33);
    assert_eq!(queue.embedding_space(), Some(&space));
    assert_eq!(queue.stats().counters.succeeded, 3); // search, batch of 32, unpadded tail
    assert!(vectors.iter().all(|vector| {
        vector.len() == before.len()
            && vector
                .iter()
                .zip(&before)
                .all(|(a, b)| (a - b).abs() <= 1e-5)
    }));
    assert!(
        identity.check_staged(&stale).is_err(),
        "old pin after new child"
    );

    let replacement =
        InferenceQueueBuilder::admitted_embedding_lane("replacement".into(), 100, provider);
    let live = identity.resident().await.unwrap().unwrap();
    cancel_and_drain(&queue, &replacement, &http, &live.backend).await;

    // Modify the executable after unloading, then exercise the *running*
    // binary rejection rather than only the cached-file preflight.
    let exe = fs::read_link(format!("/proc/{}/exe", live.backend.pid)).unwrap();
    unload_model_with_connection(connection.clone(), MODEL)
        .await
        .unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(exe)
        .unwrap()
        .write_all(&[0])
        .unwrap();
    load_model_for_recipe_with_connection(connection.clone(), MODEL, "llamacpp", &opts, &[])
        .await
        .unwrap();
    let (_, changed) = staged_live_backend(&http, MODEL).await.unwrap().unwrap();
    let error = attest_staged_child(&http, &changed).await.err().unwrap();
    assert!(
        error
            .to_string()
            .contains("executing artifact checksum mismatch"),
        "{error:#}"
    );
    let rejected = AdmittedEmbedding::activate(
        launcher,
        connection,
        &selected,
        EMBEDDING_DIMENSIONS,
        &CancellationToken::new(),
    )
    .await
    .err()
    .expect("unverified cache must not authorize a load");
    assert!(
        rejected.to_string().contains("unverified cached CPU"),
        "{rejected}"
    );
}

async fn cancel_and_drain(
    queue: &InferenceQueue,
    replacement: &InferenceQueue,
    http: &OwnedHttp,
    backend: &LiveBackend,
) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(
        KnowledgeGraph::with_storage_config(&StorageConfig {
            db_path: dir.path().to_owned(),
            embedding_dimensions: EMBEDDING_DIMENSIONS,
            ..Default::default()
        })
        .unwrap(),
    );
    let node = ObjectBuilder::location("Madcap Bay".into())
        .add_to_graph(&graph)
        .unwrap();
    graph
        .add_text_chunk(
            node,
            "A reef shelters the harbor".into(),
            ChunkType::Description,
        )
        .unwrap();
    graph
        .add_text_chunk(node, "Blue currents".into(), ChunkType::UserNote)
        .unwrap();

    let lexical = || {
        graph
            .search_chunks_fts("reef", 5)
            .unwrap()
            .into_iter()
            .map(|hit| hit.0)
            .collect::<std::collections::HashSet<_>>()
    };
    let before = lexical();
    assert!(!before.is_empty());
    let pid = backend.pid;
    let port = reqwest::Url::parse(&backend.backend_url)
        .unwrap()
        .port()
        .unwrap();
    let pause = Paused::new(pid, http.router.pid());
    pause.wait_stopped(pid).await;
    let token = CancellationToken::new();
    let mut sweep = tokio::spawn({
        let graph = graph.clone();
        let queue = queue.clone();
        let token = token.clone();
        async move {
            crate::embed_all_chunks_with_cancellation(
                &graph,
                &queue,
                EmbeddingTarget::Standard,
                token,
            )
            .await
        }
    });
    tokio::select! {
        observed = timeout(Duration::from_secs(10), pause.wait_for_queued_request(pid, port)) => {
            observed.expect("the pinned child did not receive the batch");
        }
        terminal = &mut sweep => panic!("cancel fixture ended before the child received input: {terminal:?}"),
    }
    assert!(matches!(
        queue
            .submit_search_embedding(
                "same-lane search",
                CancellationToken::new(),
                SearchCaller::User,
            )
            .await,
        Err(InferenceError::TimedOut {
            class: TimeoutClass::QueueWait
        })
    ));
    token.supersede();
    let cancelled = timeout(Duration::from_secs(2), sweep)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(matches!(
        cancelled.downcast_ref::<InferenceError>(),
        Some(InferenceError::Superseded)
    ));

    let mut contender = replacement.submit_embed("must wait for cancelled batch to drain");
    assert!(
        timeout(Duration::from_millis(120), &mut contender)
            .await
            .is_err()
    );
    assert_eq!(graph.get_stats().unwrap().embedded_count, 0);
    drop(pause);
    let vector = timeout(Duration::from_secs(8), contender)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(vector.len(), EMBEDDING_DIMENSIONS);
    let counters = queue.stats().counters;
    assert_eq!(counters.cancelled_active, 2); // queue-wait deadline plus superseded batch
    assert_eq!(counters.timed_out, 1);
    assert_eq!(counters.superseded, 1);
    assert_eq!(graph.get_stats().unwrap().embedded_count, 0);
    assert_eq!(lexical(), before);
}

#[tokio::test]
#[ignore = "requires replicated pinned cache; run make test-owned-embedding"]
async fn owned_pinned_embedding_transport() {
    let _isolated = SHARED_OWNER_TEST.lock().await;
    let launcher = launch().await;
    let result = tokio::spawn(exercise(launcher.clone())).await;
    launcher.shutdown().await;
    result.unwrap();
    eprintln!("pinned embedding proof: private runtime shut down");
}

#[tokio::test]
#[ignore = "requires replicated pinned cache and injected proxy; run make test-owned-embedding"]
async fn owned_embedding_rejects_inherited_proxy() {
    assert_eq!(
        std::env::var("http_proxy").as_deref(),
        Ok("http://127.0.0.1:1")
    );
    let launcher = launch().await;
    let result = OwnedNative::attest(launcher.clone()).await;
    launcher.shutdown().await;
    let error = result
        .err()
        .expect("a live pinned router with an inherited proxy must not attest");
    assert!(
        error.to_string().contains("proxy or process overrides"),
        "{error:#}"
    );
}
