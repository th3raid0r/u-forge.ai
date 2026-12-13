use super::*;
use crate::routing_activation::{
    BoundaryRoutes, DispatchBlocked, LegacySelection, RoutingActivation, RoutingMode,
    RoutingOperation, RoutingPhase,
};

fn settle(gate: &RoutingActivation, route: &StagedDirectChat) {
    let (target, profile_generation) = route.identity();
    gate.settle(|| {
        Ok(BoundaryRoutes {
            legacy: LegacySelection::Fixed(target.id.clone()),
            eligible: vec![target],
            profile_generation,
            device: None,
            model_pin: None,
        })
    });
}

fn routed(gate: &RoutingActivation, route: &StagedDirectChat) -> ChatRunHandle {
    route.start_routed_run(
        ChatRequest::new(vec![ChatMessage::user("fixture")]),
        None,
        CancellationToken::new(),
        Some(gate.try_prepare(None).unwrap()),
    )
}

#[tokio::test]
async fn revoked_preparation_does_not_load_or_chat_then_new_mode_drains_real_stream() {
    let http = Http::new().await;
    let route = http.route(http.runtime(), "one");
    let gate = RoutingActivation::for_admitted_operation(RoutingOperation::Chat);
    let control = gate.control();
    settle(&gate, &route);

    let stale = routed(&gate, &route);
    let mut readiness = http.next("GET /v1/health HTTP/1.1").await;
    control.request(RoutingMode::PowerSaver);
    readiness.json(health(None)).await;
    drop(readiness);
    let failure = stale.completion.await.unwrap_err();
    assert!(
        matches!(&failure, ChatRunError::Provider(message) if message.contains("superseded")),
        "{failure:?}"
    );
    assert!(poll!(Box::pin(http.listener.accept())).is_pending());
    assert_eq!(control.status().phase, RoutingPhase::Pending);
    assert!(route.runtime.active_profile().is_none());

    settle(&gate, &route);
    let mut current = routed(&gate, &route);
    http.health(None).await;
    let mut load = http.next("POST /v1/load HTTP/1.1").await;
    assert_eq!(load.body["model_name"], "one");
    control.request(RoutingMode::Performance);
    assert_eq!(control.status().phase, RoutingPhase::Draining);
    assert_eq!(
        gate.try_prepare(None).err(),
        Some(DispatchBlocked::Switching)
    );
    load.json(load_ack("one")).await;
    http.health(Some("one")).await;
    let mut stream = http.next("POST /v1/chat/completions HTTP/1.1").await;
    assert_eq!(stream.body["model"], "one");
    stream.start_sse().await;
    stream.chunk(DELTA).await;
    assert!(matches!(
        current.events.recv().await,
        Some(ChatEvent::TextDelta(_))
    ));
    control.request(RoutingMode::Legacy);
    assert_eq!(control.status().phase, RoutingPhase::Draining);
    assert_eq!(control.status().requested, RoutingMode::Legacy);
    stream.chunk(FINISH).await;
    stream.chunk(DONE).await;
    assert_eq!(control.status().phase, RoutingPhase::Draining);
    stream.end_sse().await;
    assert!(matches!(current.completion.await, Ok(None)));
    assert_eq!(control.status().phase, RoutingPhase::Pending);
    settle(&gate, &route);
    assert_eq!(
        control.status().effective().unwrap().mode,
        RoutingMode::Legacy
    );
}

#[tokio::test]
async fn warm_profile_mismatch_sends_nothing_and_truncated_stream_fences() {
    let http = Http::new().await;
    let runtime = http.runtime();
    let replaced = http.route(runtime.clone(), "one");
    let current = http.route(runtime, "one");
    let gate = RoutingActivation::for_admitted_operation(RoutingOperation::Chat);
    settle(&gate, &replaced);
    let stale = routed(&gate, &current);
    http.health(Some("one")).await;
    let failure = stale.completion.await.unwrap_err();
    assert!(
        matches!(&failure, ChatRunError::Provider(message) if message.contains("differs from the routing decision")),
        "{failure:?}"
    );
    assert!(poll!(Box::pin(http.listener.accept())).is_pending());
    assert!(current.runtime.active_profile().is_none());

    gate.invalidate();
    settle(&gate, &current);
    let run = routed(&gate, &current);
    http.health(Some("one")).await;
    let mut stream = http.next("POST /v1/chat/completions HTTP/1.1").await;
    stream.start_sse().await;
    stream.chunk(DELTA).await;
    drop(stream);
    assert!(run.completion.await.is_err());
    assert_eq!(
        gate.control().status().phase,
        RoutingPhase::RecoveryRequired
    );
    assert_eq!(
        gate.try_prepare(None).err(),
        Some(DispatchBlocked::RecoveryRequired)
    );
    let contender = activation(&current, CancellationToken::new());
    assert!(matches!(
        contender.await.unwrap(),
        Err(InferenceError::FabricUncertain)
    ));
    assert!(poll!(Box::pin(http.listener.accept())).is_pending());
}

#[tokio::test]
async fn startup_does_not_issue_a_control_after_an_unconfirmed_load() {
    use super::super::routing::OwnedChatRouting;

    let http = Http::new().await;
    let route = http.route(http.runtime(), "one");
    let startup = tokio::spawn({
        let route = route.clone();
        async move {
            OwnedChatRouting::activate(route, RoutingMode::PowerSaver, &CancellationToken::new())
                .await
        }
    });
    http.health(None).await;
    let mut load = http.next("POST /v1/load HTTP/1.1").await;
    assert_eq!(load.body["model_name"], "one");
    load.json(load_ack("wrong-model")).await;
    assert!(startup.await.unwrap().is_err());
    assert!(route.runtime.active_profile().is_none());
    assert!(matches!(
        route.activate(&CancellationToken::new()).await,
        Err(InferenceError::FabricUncertain)
    ));
    assert!(poll!(Box::pin(http.listener.accept())).is_pending());
}
