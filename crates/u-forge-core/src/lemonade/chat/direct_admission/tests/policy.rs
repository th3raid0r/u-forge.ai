use super::{super::routing::OwnedChatRouting, *};
use crate::routing_activation::{
    ActiveRoute, BoundaryRoutes, DispatchBlocked, LegacySelection, RoutingActivation, RoutingMode,
    RoutingOperation, RoutingPhase, RoutingStatus,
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

async fn open_persistent_routing(
    http: &Http,
    route: StagedDirectChat,
    commit: impl FnMut(RoutingMode, &dyn Fn() -> anyhow::Result<()>) -> anyhow::Result<()>
    + Send
    + 'static,
) -> Arc<OwnedChatRouting> {
    let startup = tokio::spawn(async move {
        OwnedChatRouting::activate_with_commit(
            route,
            RoutingMode::Performance,
            &CancellationToken::new(),
            Some(Box::new(commit)),
        )
        .await
    });
    http.health(None).await;
    http.next("POST /v1/load HTTP/1.1")
        .await
        .json(load_ack("one"))
        .await;
    http.health(Some("one")).await;
    startup.await.unwrap().unwrap()
}

async fn request_mode(owner: &OwnedChatRouting, mode: RoutingMode) -> RoutingStatus {
    let mut changes = owner.control().changes();
    owner.request_mode(mode);
    tokio::time::timeout(
        WATCHDOG,
        changes.wait_for(|status| {
            !matches!(status.phase, RoutingPhase::Pending | RoutingPhase::Draining)
        }),
    )
    .await
    .unwrap()
    .unwrap()
    .clone()
}

#[tokio::test]
async fn persistent_routing_closes_preparation_when_idle_router_evidence_is_lost() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile.toml");
    std::fs::write(&profile, "performance").unwrap();
    let http = Http::new().await;
    let route = http.route(http.runtime(), "one");
    let DirectTrust::Fixture(alive) = &route.trust else {
        unreachable!()
    };
    let alive = alive.clone();
    let owner = open_persistent_routing(&http, route, {
        let profile = profile.clone();
        move |mode, before_rename| {
            before_rename()?;
            std::fs::write(
                &profile,
                match mode {
                    RoutingMode::Legacy => "",
                    RoutingMode::Performance => "performance",
                    RoutingMode::PowerSaver => "power_saver",
                },
            )?;
            Ok(())
        }
    })
    .await;
    assert_eq!(
        owner.control().status().effective().unwrap().mode,
        RoutingMode::Performance
    );
    alive.store(false, Ordering::Release);

    let status = request_mode(&owner, RoutingMode::PowerSaver).await;
    assert_eq!(status.phase, RoutingPhase::RevalidationFailed);
    assert_eq!(status.saved_mode(), Some(RoutingMode::Performance));
    assert!(status.effective().is_none());
    assert!(status.previous().is_none());
    assert!(status.save_error.is_none());
    assert_eq!(std::fs::read_to_string(&profile).unwrap(), "performance");
    assert!(matches!(
        owner.start_run(
            ChatRequest::new(vec![ChatMessage::user("fixture")]),
            CancellationToken::new(),
        ),
        Err(InferenceError::CapabilityUnavailable { .. })
    ));
    assert!(poll!(Box::pin(http.listener.accept())).is_pending());

    // An explicit retry still needs evidence; only then can it send or save.
    alive.store(true, Ordering::Release);
    let status = request_mode(&owner, RoutingMode::PowerSaver).await;
    assert_eq!(status.saved_mode(), Some(RoutingMode::PowerSaver));
    assert_eq!(status.effective().unwrap().mode, RoutingMode::PowerSaver);
    assert_eq!(std::fs::read_to_string(&profile).unwrap(), "power_saver");

    let status = request_mode(&owner, RoutingMode::Legacy).await;
    assert_eq!(status.saved_mode(), Some(RoutingMode::Legacy));
    assert!(matches!(
        status.effective().unwrap().route,
        ActiveRoute::Available { .. }
    ));
    assert_eq!(std::fs::read_to_string(&profile).unwrap(), "");
}

#[cfg(target_os = "linux")]
const CPU_PROFILE: &str = "manual_routing_preference = 'performance'\n[chat]\npreferred_device = 'cpu'\n[chat.cpu]\nmodel = 'Gemma-4-E4B-it-GGUF'\n";

#[cfg(target_os = "linux")]
#[tokio::test]
async fn persistent_routing_distinguishes_router_loss_before_and_after_rename() {
    use crate::{AppConfig, lemonade::cpu_chat::preference::PreferenceFile};

    for lost_before_rename in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("u-forge.toml");
        std::fs::write(&profile, CPU_PROFILE).unwrap();
        let mut preference = PreferenceFile::open(&AppConfig::load(&profile).unwrap()).unwrap();
        let http = Http::new().await;
        let route = http.route(http.runtime(), "one");
        let DirectTrust::Fixture(alive) = &route.trust else {
            unreachable!()
        };
        let alive = alive.clone();
        let owner = open_persistent_routing(&http, route, move |mode, validate| {
            preference.commit(mode, || {
                // Called after the actual profile file was staged and synced.
                if lost_before_rename {
                    alive.store(false, Ordering::Release);
                }
                validate()
            })?;
            // Rename has committed, but nothing has published a route yet.
            alive.store(false, Ordering::Release);
            Ok(())
        })
        .await;

        let status = request_mode(&owner, RoutingMode::PowerSaver).await;
        assert_eq!(status.phase, RoutingPhase::RevalidationFailed);
        assert_eq!(status.requested, RoutingMode::PowerSaver);
        assert!(status.effective().is_none());
        assert!(status.save_error.is_none());
        let written = std::fs::read_to_string(&profile).unwrap();
        if lost_before_rename {
            assert_eq!(status.saved_mode(), Some(RoutingMode::Performance));
            assert_eq!(written, CPU_PROFILE);
        } else {
            assert_eq!(status.saved_mode(), Some(RoutingMode::PowerSaver));
            assert!(written.contains("power_saver"));
        }
        assert!(matches!(
            owner.start_run(
                ChatRequest::new(vec![ChatMessage::user("fixture")]),
                CancellationToken::new(),
            ),
            Err(InferenceError::CapabilityUnavailable { .. })
        ));
        assert!(poll!(Box::pin(http.listener.accept())).is_pending());
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn persistent_routing_can_coalesce_or_detach_while_profile_is_staged() {
    use crate::{AppConfig, lemonade::cpu_chat::preference::PreferenceFile};

    for detach in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("u-forge.toml");
        std::fs::write(&profile, CPU_PROFILE).unwrap();
        let mut preference = PreferenceFile::open(&AppConfig::load(&profile).unwrap()).unwrap();
        let (staged, staged_rx) = tokio::sync::oneshot::channel();
        let (resume, resume_rx) = std::sync::mpsc::channel();
        let (finished, finished_rx) = tokio::sync::oneshot::channel();
        let mut staged = Some(staged);
        let mut finished = Some(finished);
        let http = Http::new().await;
        let route = http.route(http.runtime(), "one");
        let owner = open_persistent_routing(&http, route, move |mode, validate| {
            let save = preference.commit(mode, || {
                staged.take().unwrap().send(()).unwrap();
                resume_rx.recv_timeout(WATCHDOG).unwrap();
                validate()
            });
            finished.take().unwrap().send(save.is_err()).unwrap();
            save
        })
        .await;
        let mut changes = owner.control().changes();
        owner.request_mode(RoutingMode::PowerSaver);
        tokio::time::timeout(WATCHDOG, staged_rx)
            .await
            .unwrap()
            .unwrap();
        if detach {
            owner.detach();
            assert_eq!(owner.control().status().phase, RoutingPhase::Detached);
        } else {
            owner.request_mode(RoutingMode::Performance);
            let status = owner.control().status();
            assert_eq!(status.requested, RoutingMode::Performance);
            assert_eq!(status.phase, RoutingPhase::Pending);
            assert!(status.effective().is_none());
        }
        resume.send(()).unwrap();
        assert!(
            tokio::time::timeout(WATCHDOG, finished_rx)
                .await
                .unwrap()
                .unwrap()
        );
        let status = tokio::time::timeout(
            WATCHDOG,
            changes.wait_for(|s| s.phase != RoutingPhase::Pending),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(status.saved_mode(), Some(RoutingMode::Performance));
        assert_eq!(
            status.effective().map(|r| r.mode),
            (!detach).then_some(RoutingMode::Performance)
        );
        assert_eq!(std::fs::read_to_string(&profile).unwrap(), CPU_PROFILE);
    }
}

#[tokio::test]
async fn persistent_routing_keeps_valid_incumbent_after_a_save_error() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile.toml");
    std::fs::write(&profile, "performance").unwrap();
    let not_a_directory = profile.join("unwritable");
    let http = Http::new().await;
    let owner = open_persistent_routing(&http, http.route(http.runtime(), "one"), move |_, _| {
        std::fs::write(&not_a_directory, "power_saver")?;
        Ok(())
    })
    .await;
    let status = request_mode(&owner, RoutingMode::PowerSaver).await;
    assert_eq!(status.saved_mode(), Some(RoutingMode::Performance));
    assert!(
        status
            .save_error
            .as_ref()
            .is_some_and(|e| e.contains("Could not save routing mode"))
    );
    assert_eq!(status.effective().unwrap().mode, RoutingMode::Performance);
    assert_eq!(std::fs::read_to_string(&profile).unwrap(), "performance");
    let run = owner
        .start_run(
            ChatRequest::new(vec![ChatMessage::user("fixture")]),
            CancellationToken::new(),
        )
        .unwrap();
    http.health(Some("one")).await;
    let mut stream = http.next("POST /v1/chat/completions HTTP/1.1").await;
    stream.start_sse().await;
    stream.chunk(FINISH).await;
    stream.chunk(DONE).await;
    stream.end_sse().await;
    assert!(matches!(run.completion.await, Ok(None)));
}
