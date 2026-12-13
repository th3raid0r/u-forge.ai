use super::*;
use std::cell::Cell;
use u_forge_core::{
    ChunkType, EMBEDDING_DIMENSIONS, EmbeddingSpace, EmbeddingTarget,
    HIGH_QUALITY_EMBEDDING_DIMENSIONS, KnowledgeGraph, ObjectMetadata,
};

fn target(id: &str, model: &str, class: RouteClass) -> RouteTarget {
    RouteTarget {
        id: id.into(),
        model: model.into(),
        class,
    }
}

fn routes(eligible: Vec<RouteTarget>, legacy_target: &str) -> BoundaryRoutes {
    BoundaryRoutes {
        eligible,
        device: None,
        model_pin: None,
        legacy_target: Some(legacy_target.into()),
    }
}

fn cpu_and_gpu() -> BoundaryRoutes {
    routes(
        vec![
            target("cpu", "cpu-model", RouteClass::Cpu),
            target("gpu", "gpu-model", RouteClass::Gpu),
        ],
        "cpu",
    )
}

#[test]
fn a_batch_or_stream_holds_the_old_route_then_applies_one_latest_request() {
    for operation in [RoutingOperation::StandardEmbedding, RoutingOperation::Chat] {
        let driver = RoutingActivation::for_admitted_operation(operation);
        driver.settle(|| Ok(cpu_and_gpu()));
        let control = driver.control();
        let active = driver.try_start().unwrap();
        assert_eq!(active.target().id, "cpu");
        let mut status = control.changes();
        for mode in [
            RoutingMode::Performance,
            RoutingMode::PowerSaver,
            RoutingMode::Performance,
        ] {
            control.request(mode);
            assert_eq!(control.status().requested, mode);
            assert_eq!(
                control.status().effective.unwrap().mode,
                RoutingMode::Legacy
            );
            assert_eq!(control.status().phase, RoutingPhase::Draining);
            assert_eq!(driver.try_start().err(), Some(DispatchBlocked::Switching));
            driver.settle(|| panic!("revalidated while work owned the gate"));
        }
        assert_eq!(active.target().id, "cpu");
        assert_eq!(status.borrow_and_update().phase, RoutingPhase::Draining);
        active.finish();
        assert!(
            status.has_changed().unwrap(),
            "driver must wake when work reaches its boundary"
        );
        assert_eq!(status.borrow_and_update().phase, RoutingPhase::Pending);
        assert_eq!(driver.try_start().err(), Some(DispatchBlocked::Switching));

        let revalidations = Cell::new(0);
        for _ in 0..2 {
            driver.settle(|| {
                revalidations.set(revalidations.get() + 1);
                // GPU was eligible before the batch; fresh boundary evidence excludes it.
                Ok(routes(
                    vec![target("cpu", "cpu-model", RouteClass::Cpu)],
                    "cpu",
                ))
            });
        }
        assert_eq!(revalidations.get(), 1);
        assert_eq!(
            control.status().effective.unwrap().route,
            ActiveRoute::Available {
                target: target("cpu", "cpu-model", RouteClass::Cpu),
                reason: Some(SelectionReason::CompatibleFallback),
            }
        );
        assert_eq!(
            control.status().effective.unwrap().mode,
            RoutingMode::Performance
        );
        let next = driver.try_start().unwrap();
        assert_eq!(next.target().id, "cpu");
        next.finish();
        control.request(RoutingMode::Legacy);
        assert_eq!(driver.try_start().err(), Some(DispatchBlocked::Switching));
        driver.settle(|| Ok(cpu_and_gpu()));
        let legacy = driver.try_start().unwrap();
        assert_eq!(legacy.target().id, "cpu");
        legacy.finish();
    }
}

#[test]
fn returning_to_incumbent_elides_switch_unless_evidence_was_invalidated() {
    let driver = RoutingActivation::for_admitted_operation(RoutingOperation::Chat);
    let control = driver.control();
    driver.settle(|| Ok(cpu_and_gpu()));
    let first = driver.try_start().unwrap();
    control.request(RoutingMode::Performance);
    control.request(RoutingMode::Legacy);
    first.finish();
    driver.settle(|| panic!("mode returned to the incumbent without an evidence change"));

    let second = driver.try_start().unwrap();
    driver.invalidate();
    control.request(RoutingMode::PowerSaver);
    control.request(RoutingMode::Legacy);
    second.finish();
    assert_eq!(driver.try_start().err(), Some(DispatchBlocked::Switching));
    driver.settle(|| Ok(routes(vec![], "cpu")));
    assert_eq!(
        control.status().effective.unwrap().route,
        ActiveRoute::Unavailable
    );
    assert_eq!(driver.try_start().err(), Some(DispatchBlocked::NoRoute));
}

#[test]
fn saver_routes_ordinary_cpu_work_and_distinguishes_explicit_gpu_requests() {
    let driver = RoutingActivation::for_admitted_operation(RoutingOperation::StandardEmbedding);
    let control = driver.control();
    control.request(RoutingMode::PowerSaver);
    driver.settle(|| Ok(cpu_and_gpu()));
    let work = driver.try_start().unwrap();
    assert_eq!(work.target().class, RouteClass::Cpu);
    work.finish();

    driver.invalidate();
    driver.settle(|| {
        Ok(BoundaryRoutes {
            model_pin: Some("gpu-model".into()),
            device: Some(ChatDevice::Gpu),
            ..cpu_and_gpu()
        })
    });
    let effective = control.status().effective.unwrap();
    assert_eq!(
        (effective.pin, effective.device),
        (PinStatus::Honored, DeviceStatus::Honored)
    );
    assert_eq!(
        effective.route,
        ActiveRoute::Deferred(SaverDeferral::ExplicitGpuRequest)
    );
    assert_eq!(driver.try_start().err(), Some(DispatchBlocked::NoRoute));
    control.request(RoutingMode::Performance);
    driver.settle(|| {
        Ok(BoundaryRoutes {
            model_pin: Some("gpu-model".into()),
            device: Some(ChatDevice::Gpu),
            ..cpu_and_gpu()
        })
    });
    let work = driver.try_start().unwrap();
    assert_eq!(work.target().model, "gpu-model");
    work.finish();
}

#[test]
fn unresolved_boundary_blocks_the_switch_and_does_not_reopen_legacy() {
    let driver = RoutingActivation::for_admitted_operation(RoutingOperation::Chat);
    driver.settle(|| Ok(cpu_and_gpu()));
    let control = driver.control();
    let work = driver.try_start().unwrap();
    control.request(RoutingMode::PowerSaver);
    drop(work); // Lost ownership of the wire boundary; NOT trusted completion.
    control.request(RoutingMode::Legacy);
    driver.invalidate();
    driver.settle(|| panic!("a policy action is not recovery evidence"));
    assert_eq!(control.status().requested, RoutingMode::PowerSaver);
    assert_eq!(control.status().phase, RoutingPhase::RecoveryRequired);
    assert!(control.status().effective.is_none());
    assert_eq!(
        driver.try_start().err(),
        Some(DispatchBlocked::RecoveryRequired)
    );
    drop(driver);
    assert_eq!(control.status().phase, RoutingPhase::Detached);
}

#[test]
fn bad_evidence_is_not_an_effective_route_and_can_be_revalidated_explicitly() {
    let driver = RoutingActivation::for_admitted_operation(RoutingOperation::Chat);
    let control = driver.control();
    driver.settle(|| Ok(cpu_and_gpu()));
    control.request(RoutingMode::Performance);
    driver.settle(|| Err(EvidenceUnavailable));
    assert_eq!(control.status().phase, RoutingPhase::RevalidationFailed);
    assert_eq!(control.status().effective, None);
    assert_eq!(driver.try_start().err(), Some(DispatchBlocked::NoRoute));
    control.request(RoutingMode::Performance);
    driver.settle(|| Ok(cpu_and_gpu()));
    let selected = driver.try_start().unwrap();
    assert_eq!(selected.target().id, "gpu");
    selected.finish();
}

fn space(model: &str, dimensions: usize) -> EmbeddingSpace {
    EmbeddingSpace {
        model: model.into(),
        checkpoint_revision: "fixture-v1".into(),
        preprocessing: "literal-v1".into(),
        output_transform: "normalize-v1".into(),
        implementation: "fixture-v1".into(),
        dimensions,
    }
}

#[test]
fn hq_deferral_preserves_vectors_and_resumes_on_the_same_eligible_space() {
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let object = graph
        .add_object(ObjectMetadata::new("Location".into(), "Archive".into()))
        .unwrap();
    let a = graph
        .add_text_chunk(object, "Previously indexed".into(), ChunkType::Description)
        .unwrap()[0];
    let b = graph
        .add_text_chunk(
            object,
            "Not yet indexed in HQ".into(),
            ChunkType::Description,
        )
        .unwrap()[0];
    let standard_space = space("standard", EMBEDDING_DIMENSIONS);
    let hq_space = space("hq", HIGH_QUALITY_EMBEDDING_DIMENSIONS);
    let mut standard = vec![0.; standard_space.dimensions];
    standard[0] = 1.;
    let mut hq = vec![0.; hq_space.dimensions];
    hq[0] = 1.;
    for id in [a, b] {
        graph
            .upsert_chunk_embedding(&standard_space, id, &standard)
            .unwrap();
    }
    graph.upsert_chunk_embedding_hq(&hq_space, a, &hq).unwrap();
    let existing = graph.search_chunks_semantic_hq(&hq_space, &hq, 2).unwrap();
    let incompatible = space("other-hq", hq_space.dimensions);
    let eligible_hq = || {
        assert!(
            graph
                .check_embedding_space(EmbeddingTarget::HighQuality, &incompatible)
                .is_err()
        );
        graph
            .check_embedding_space(EmbeddingTarget::HighQuality, &hq_space)
            .unwrap();
        // The serving caller must filter out the same-width but different-space CPU route.
        routes(vec![target("hq", "hq", RouteClass::Gpu)], "hq")
    };
    for operation in [
        RoutingOperation::HqEmbeddingWrite,
        RoutingOperation::HqEmbeddingQuery,
    ] {
        let driver = RoutingActivation::for_admitted_operation(operation);
        let control = driver.control();
        control.request(RoutingMode::PowerSaver);
        driver.settle(|| Ok(eligible_hq()));
        assert_eq!(control.status().operation, operation);
        assert_eq!(
            control.status().effective.unwrap().route,
            ActiveRoute::Deferred(SaverDeferral::NoOrdinarySaverRoute)
        );
        assert_eq!(driver.try_start().err(), Some(DispatchBlocked::NoRoute));
        assert_eq!(
            graph.search_chunks_semantic_hq(&hq_space, &hq, 2).unwrap(),
            existing
        );
        assert_eq!(
            graph
                .get_unembedded_chunks_hq()
                .unwrap()
                .iter()
                .map(|c| c.id)
                .collect::<Vec<_>>(),
            [b]
        );
        assert!(graph.get_unembedded_chunks().unwrap().is_empty());

        control.request(RoutingMode::Performance);
        driver.settle(|| Ok(eligible_hq()));
        let resumed = driver.try_start().unwrap();
        assert_eq!(resumed.target().model, "hq");
        resumed.finish();
    }
}
