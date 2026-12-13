use super::*;
use crate::{
    ChatDevice, ChunkType, EmbeddingTarget, KnowledgeGraph, ObjectBuilder,
    config::StorageConfig,
    routing_activation::{
        BoundaryRoutes, LegacySelection, RoutingActivation, RoutingMode, RoutingOperation,
        RoutingPhase,
    },
};

fn chat_policy() -> RoutingActivation {
    let policy = RoutingActivation::for_admitted_operation(RoutingOperation::Chat);
    policy.control().request(RoutingMode::Performance);
    settle(&policy);
    policy
}

fn settle(policy: &RoutingActivation) {
    policy.settle(|| {
        Ok(BoundaryRoutes {
            profile_generation: ProfileGeneration(42),
            eligible: vec![RouteTarget {
                id: "chat".into(),
                model: "chat".into(),
                class: RouteClass::Cpu,
            }],
            device: Some(ChatDevice::Cpu),
            model_pin: Some("chat".into()),
            legacy: LegacySelection::Fixed("chat".into()),
        })
    });
}

fn companion(fixture: &Fixture, policy: &RoutingActivation) -> AdmittedEmbedding {
    let provider = fixture.provider("standard");
    let (target, generation) = provider.route_identity();
    provider.bind_fixed_companion(policy.fixed_companion(target, generation))
}

#[tokio::test]
async fn switch_waits_for_joint_drain_and_does_not_start_a_queued_tail() {
    let _isolated = SHARED_OWNER_TEST.lock().await;
    let fixture = Fixture::new().await;
    let policy = chat_policy();
    let provider = companion(&fixture, &policy);
    let queue =
        InferenceQueueBuilder::admitted_embedding_lane("standard".into(), 1, provider.clone());
    let replacement =
        InferenceQueueBuilder::admitted_embedding_lane("replacement".into(), 1, provider);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(
        KnowledgeGraph::with_storage_config(&StorageConfig {
            db_path: dir.path().to_owned(),
            embedding_dimensions: 1,
            ..Default::default()
        })
        .unwrap(),
    );
    let node = ObjectBuilder::location("Port".into())
        .add_to_graph(&graph)
        .unwrap();
    for i in 0..33 {
        graph
            .add_text_chunk(node, format!("Reef {i}"), ChunkType::UserNote)
            .unwrap();
    }
    let texts: Vec<_> = graph
        .get_unembedded_chunks()
        .unwrap()
        .into_iter()
        .map(|chunk| chunk.content)
        .collect();
    let lexical = graph.search_chunks_fts("reef", 64).unwrap();
    let mut status = policy.control().changes();
    let bulk = tokio::spawn({
        let (graph, queue) = (graph.clone(), queue.clone());
        async move {
            crate::embed_all_chunks(&graph, &queue, EmbeddingTarget::Standard)
                .await
                .unwrap()
        }
    });
    let batch = fixture.embedding("standard", &texts[..32]).await;
    assert!(matches!(
        policy.try_prepare(None),
        Err(DispatchBlocked::InFlight)
    ));
    assert!(matches!(
        replacement
            .submit_search_embedding("query", CancellationToken::new(), SearchCaller::User)
            .await,
        Err(InferenceError::FabricBusy)
    ));
    policy.control().request(RoutingMode::PowerSaver);
    settle(&policy);
    assert_eq!(status.borrow().phase, RoutingPhase::Draining);
    assert_eq!(
        status.borrow().previous().unwrap().mode,
        RoutingMode::Performance
    );
    let body = vectors("standard", &(0..32).map(|i| (i, 1.0)).collect::<Vec<_>>());
    respond(batch, body).await;
    let result = timeout(DEADLINE, bulk).await.unwrap().unwrap();
    assert_eq!((result.stored, result.skipped), (0, 33));
    timeout(
        DEADLINE,
        status.wait_for(|s| s.phase == RoutingPhase::Pending),
    )
    .await
    .unwrap()
    .unwrap();
    settle(&policy);
    assert_eq!(
        status.borrow().effective().unwrap().mode,
        RoutingMode::PowerSaver
    );
    fixture.no_dispatch().await;
    assert_eq!(graph.get_stats().unwrap().embedded_count, 0);
    assert_eq!(graph.search_chunks_fts("reef", 64).unwrap(), lexical);
    assert!(policy.try_prepare(None).is_ok());
}

#[tokio::test]
async fn mode_round_trip_revokes_the_prepared_embedding_first_send() {
    let _isolated = SHARED_OWNER_TEST.lock().await;
    let fixture = Fixture::new().await;
    let policy = chat_policy();
    let provider = companion(&fixture, &policy);
    let token = CancellationToken::new();
    let prepared = provider
        .dispatch_policy(EmbeddingOrigin::Bulk, &token)
        .await
        .unwrap();
    assert!(matches!(
        policy.try_prepare(None),
        Err(DispatchBlocked::Preparing)
    ));
    policy.control().request(RoutingMode::PowerSaver);
    policy.control().request(RoutingMode::Performance);
    assert_eq!(policy.control().status().phase, RoutingPhase::Effective);
    let result = provider
        .target
        .serving
        .clone()
        .run_embedding_sequence_with_policy(
            EmbeddingOrigin::Bulk,
            &token,
            prepared,
            move |sequence| {
                Box::pin(async move {
                    provider
                        .singleton(sequence, "must not send".into(), false)
                        .await
                })
            },
        )
        .await;
    assert!(matches!(result, Err(InferenceError::Superseded)));
    let (mut readiness, _) = timeout(DEADLINE, fixture.listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut byte = [0];
    assert_eq!(
        timeout(DEADLINE, readiness.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0,
        "revocation allowed only the read-only connection, no request bytes"
    );
    assert!(policy.try_prepare(None).is_ok());
}
