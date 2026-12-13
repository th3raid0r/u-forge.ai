mod handoff;

use super::*;
use crate::{
    ChunkType, EMBEDDING_DIMENSIONS, EmbeddingSpace, EmbeddingTarget,
    HIGH_QUALITY_EMBEDDING_DIMENSIONS, KnowledgeGraph, ObjectMetadata,
};
use std::{cell::Cell, task::Poll};

fn target(id: &str, model: &str, class: RouteClass) -> RouteTarget {
    RouteTarget {
        id: id.into(),
        model: model.into(),
        class,
    }
}

fn routes(eligible: Vec<RouteTarget>, legacy_target: &str) -> BoundaryRoutes {
    BoundaryRoutes {
        profile_generation: ProfileGeneration(1),
        eligible,
        device: None,
        model_pin: None,
        legacy: LegacySelection::Fixed(legacy_target.into()),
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

fn admit_for_test(prepared: PreparedRoute, target_id: &str) -> PossiblySentRoute {
    prepared
        .first_handoff(
            AdmittedProfile {
                target_id,
                generation: ProfileGeneration(1),
            },
            || Ok::<_, ()>(()),
        )
        .unwrap()
        .0
}

#[test]
fn a_late_rename_updates_saved_intent_without_reopening_an_unsaved_incumbent() {
    let driver = RoutingActivation::for_persistent_chat(RoutingMode::Performance);
    driver.settle(|| Ok(cpu_and_gpu()));
    let control = driver.control();
    control.request(RoutingMode::PowerSaver);
    assert_eq!(
        driver.begin_persistent_change(),
        Some((RoutingMode::PowerSaver, true))
    );
    control.request(RoutingMode::Legacy);
    driver.settle_persistent_change(RoutingMode::PowerSaver, Ok(cpu_and_gpu()), Some(Ok(())));
    assert_eq!(control.status().requested, RoutingMode::Legacy);
    assert_eq!(control.status().saved_mode(), Some(RoutingMode::PowerSaver));
    assert_eq!(control.status().phase, RoutingPhase::Pending);

    control.request(RoutingMode::Performance);
    assert_eq!(
        driver.try_prepare(None).err(),
        Some(DispatchBlocked::Switching)
    );
    assert_eq!(
        driver.begin_persistent_change(),
        Some((RoutingMode::Performance, true))
    );
    driver.settle_persistent_change(RoutingMode::Performance, Ok(cpu_and_gpu()), Some(Ok(())));
    assert_eq!(
        control.status().effective().unwrap().mode,
        RoutingMode::Performance
    );
}

#[test]
fn persistent_switch_waits_for_both_embedding_drain_and_publication() {
    for wire_finishes_first in [false, true] {
        let driver = RoutingActivation::for_persistent_chat(RoutingMode::Performance);
        driver.settle(|| Ok(cpu_and_gpu()));
        let control = driver.control();
        let companion = driver.fixed_companion(
            target("standard", "standard-model", RouteClass::Cpu),
            ProfileGeneration(1),
        );
        let publication = companion.begin_bulk_publication().unwrap();
        let wire = admit_for_test(companion.try_prepare().unwrap(), "standard");
        control.request(RoutingMode::PowerSaver);
        assert_eq!(driver.begin_persistent_change(), None);

        // A physical terminal can precede SQLite publication; cancellation
        // can also drop the producer while the transport is still draining.
        let assert_still_draining = || {
            assert_eq!(control.status().phase, RoutingPhase::Draining);
            assert_eq!(driver.begin_persistent_change(), None);
        };
        if wire_finishes_first {
            wire.confirm_completion();
            assert_still_draining();
            drop(publication);
        } else {
            drop(publication);
            assert_still_draining();
            wire.confirm_completion();
        }
        assert_eq!(
            driver.begin_persistent_change(),
            Some((RoutingMode::PowerSaver, true))
        );
        assert_eq!(
            companion.try_prepare().err(),
            Some(DispatchBlocked::Switching)
        );
        driver.settle_persistent_change(RoutingMode::PowerSaver, Ok(cpu_and_gpu()), Some(Ok(())));
        assert_eq!(control.status().saved_mode(), Some(RoutingMode::PowerSaver));
        assert!(companion.try_prepare().is_ok());
    }
}

#[test]
fn a_batch_or_stream_holds_the_old_route_then_applies_one_latest_request() {
    for operation in [RoutingOperation::StandardEmbedding, RoutingOperation::Chat] {
        let driver = RoutingActivation::for_admitted_operation(operation);
        driver.settle(|| Ok(cpu_and_gpu()));
        let control = driver.control();
        let active = admit_for_test(driver.try_prepare(None).unwrap(), "cpu");
        let mut status = control.changes();
        for mode in [
            RoutingMode::Performance,
            RoutingMode::PowerSaver,
            RoutingMode::Performance,
        ] {
            control.request(mode);
            assert_eq!(control.status().requested, mode);
            assert_eq!(
                control.status().previous().unwrap().mode,
                RoutingMode::Legacy
            );
            assert_eq!(control.status().phase, RoutingPhase::Draining);
            assert!(control.status().effective().is_none());
            assert_eq!(
                driver.try_prepare(None).err(),
                Some(DispatchBlocked::Switching)
            );
            driver.settle(|| panic!("revalidated while work owned the gate"));
        }
        assert_eq!(status.borrow_and_update().phase, RoutingPhase::Draining);
        active.confirm_completion();
        assert!(
            status.has_changed().unwrap(),
            "driver must wake when work reaches its boundary"
        );
        assert_eq!(status.borrow_and_update().phase, RoutingPhase::Pending);
        assert_eq!(
            driver.try_prepare(None).err(),
            Some(DispatchBlocked::Switching)
        );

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
            control.status().effective().unwrap().route,
            ActiveRoute::Available {
                target: target("cpu", "cpu-model", RouteClass::Cpu),
                reason: Some(SelectionReason::CompatibleFallback),
            }
        );
        assert_eq!(
            control.status().effective().unwrap().mode,
            RoutingMode::Performance
        );
        let next = driver.try_prepare(None).unwrap();
        assert_eq!(next.target().id, "cpu");
        drop(next);
        control.request(RoutingMode::Legacy);
        assert_eq!(
            driver.try_prepare(None).err(),
            Some(DispatchBlocked::Switching)
        );
        driver.settle(|| Ok(cpu_and_gpu()));
        let legacy = driver.try_prepare(None).unwrap();
        assert_eq!(legacy.target().id, "cpu");
    }
}

#[test]
fn returning_to_incumbent_elides_switch_unless_evidence_was_invalidated() {
    let driver = RoutingActivation::for_admitted_operation(RoutingOperation::Chat);
    let control = driver.control();
    driver.settle(|| Ok(cpu_and_gpu()));
    let first = admit_for_test(driver.try_prepare(None).unwrap(), "cpu");
    control.request(RoutingMode::Performance);
    control.request(RoutingMode::Legacy);
    first.confirm_completion();
    driver.settle(|| panic!("mode returned to the incumbent without an evidence change"));

    let second = admit_for_test(driver.try_prepare(None).unwrap(), "cpu");
    driver.invalidate();
    control.request(RoutingMode::PowerSaver);
    control.request(RoutingMode::Legacy);
    second.confirm_completion();
    assert_eq!(
        driver.try_prepare(None).err(),
        Some(DispatchBlocked::Switching)
    );
    driver.settle(|| Ok(routes(vec![], "cpu")));
    assert_eq!(
        control.status().effective().unwrap().route,
        ActiveRoute::NoEligibleRoute
    );
    assert_eq!(
        driver.try_prepare(None).err(),
        Some(DispatchBlocked::NoRoute)
    );
}

#[test]
fn saver_routes_ordinary_cpu_work_and_distinguishes_explicit_gpu_requests() {
    let driver = RoutingActivation::for_admitted_operation(RoutingOperation::StandardEmbedding);
    let control = driver.control();
    control.request(RoutingMode::PowerSaver);
    driver.settle(|| Ok(cpu_and_gpu()));
    let work = driver.try_prepare(None).unwrap();
    assert_eq!(work.target().class, RouteClass::Cpu);
    drop(work);

    driver.invalidate();
    driver.settle(|| {
        Ok(BoundaryRoutes {
            model_pin: Some("gpu-model".into()),
            device: Some(ChatDevice::Gpu),
            ..cpu_and_gpu()
        })
    });
    let status = control.status();
    let effective = status.effective().unwrap();
    assert_eq!(
        (effective.pin, effective.device),
        (PinStatus::Honored, DeviceStatus::Honored)
    );
    assert_eq!(
        effective.route,
        ActiveRoute::Deferred(SaverDeferral::ExplicitGpuRequest)
    );
    assert_eq!(
        driver.try_prepare(None).err(),
        Some(DispatchBlocked::NoRoute)
    );
    control.request(RoutingMode::Performance);
    driver.settle(|| {
        Ok(BoundaryRoutes {
            model_pin: Some("gpu-model".into()),
            device: Some(ChatDevice::Gpu),
            ..cpu_and_gpu()
        })
    });
    let work = driver.try_prepare(None).unwrap();
    assert_eq!(work.target().model, "gpu-model");
}

#[test]
fn unresolved_boundary_blocks_the_switch_and_does_not_reopen_legacy() {
    let driver = RoutingActivation::for_admitted_operation(RoutingOperation::Chat);
    driver.settle(|| Ok(cpu_and_gpu()));
    let control = driver.control();
    let work = admit_for_test(driver.try_prepare(None).unwrap(), "cpu");
    control.request(RoutingMode::PowerSaver);
    drop(work); // Lost ownership of the wire boundary; NOT trusted completion.
    control.request(RoutingMode::Legacy);
    driver.invalidate();
    driver.settle(|| panic!("a policy action is not recovery evidence"));
    assert_eq!(control.status().requested, RoutingMode::PowerSaver);
    assert_eq!(control.status().phase, RoutingPhase::RecoveryRequired);
    assert!(control.status().effective().is_none());
    assert_eq!(
        driver.try_prepare(None).err(),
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
    assert_eq!(control.status().effective(), None);
    assert_eq!(
        driver.try_prepare(None).err(),
        Some(DispatchBlocked::NoRoute)
    );
    control.request(RoutingMode::Performance);
    driver.settle(|| Ok(cpu_and_gpu()));
    let selected = driver.try_prepare(None).unwrap();
    assert_eq!(selected.target().id, "gpu");
}

#[tokio::test]
async fn waiting_consumer_wakes_on_completion_even_if_policy_is_unchanged() {
    for coalesce in [false, true] {
        let driver = RoutingActivation::for_admitted_operation(RoutingOperation::Chat);
        let control = driver.control();
        driver.settle(|| Ok(cpu_and_gpu()));
        let active = admit_for_test(driver.try_prepare(None).unwrap(), "cpu");
        if coalesce {
            control.request(RoutingMode::Performance);
            control.request(RoutingMode::Legacy);
        }
        let mut changes = control.changes();
        let next = async {
            loop {
                drop(changes.borrow_and_update());
                match driver.try_prepare(None) {
                    Ok(next) => break next,
                    Err(DispatchBlocked::InFlight) => changes.changed().await.unwrap(),
                    Err(other) => panic!("unexpected block: {other:?}"),
                }
            }
        };
        tokio::pin!(next);
        assert!(futures::poll!(&mut next).is_pending());
        active.confirm_completion();
        let Poll::Ready(next) = futures::poll!(&mut next) else {
            panic!("consumer is still waiting after ordinary completion (coalesced={coalesce})");
        };
        assert_eq!(next.target().id, "cpu");
    }
}

#[test]
fn legacy_honors_each_exact_existing_worker_choice_without_fallback() {
    let driver = RoutingActivation::for_admitted_operation(RoutingOperation::StandardEmbedding);
    driver.settle(|| {
        Ok(BoundaryRoutes {
            legacy: LegacySelection::PerDispatch,
            ..cpu_and_gpu()
        })
    });
    for choice in [None, Some("ineligible")] {
        assert_eq!(
            driver.try_prepare(choice).err(),
            Some(DispatchBlocked::LegacyNoSelection)
        );
    }
    for worker in ["gpu", "cpu", "gpu"] {
        let prepared = driver.try_prepare(Some(worker)).unwrap();
        assert_eq!(prepared.target().id, worker);
        admit_for_test(prepared, worker).confirm_completion();
    }
    let control = driver.control();
    control.request(RoutingMode::PowerSaver);
    driver.settle(|| Ok(cpu_and_gpu()));
    assert_eq!(driver.try_prepare(Some("gpu")).unwrap().target().id, "cpu");
    control.request(RoutingMode::Legacy);
    driver.settle(|| {
        Ok(BoundaryRoutes {
            legacy: LegacySelection::PerDispatch,
            ..cpu_and_gpu()
        })
    });
    assert_eq!(driver.try_prepare(Some("gpu")).unwrap().target().id, "gpu");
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
        let snapshot = eligible_hq();
        driver.settle(|| Ok(snapshot));
        assert_eq!(control.status().operation, operation);
        assert_eq!(
            control.status().effective().unwrap().route,
            ActiveRoute::Deferred(SaverDeferral::NoOrdinarySaverRoute)
        );
        assert_eq!(
            driver.try_prepare(None).err(),
            Some(DispatchBlocked::NoRoute)
        );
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
        let snapshot = eligible_hq();
        driver.settle(|| Ok(snapshot));
        let resumed = driver.try_prepare(None).unwrap();
        assert_eq!(resumed.target().model, "hq");
    }
}
