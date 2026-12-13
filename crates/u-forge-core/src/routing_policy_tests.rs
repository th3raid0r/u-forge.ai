use super::*;
use ManualRoutingPreference::{Performance, PowerSaver};
use RouteClass::{Cpu, Gpu, GpuWithXdna, Npu};
use SelectionReason::{
    CompatibleFallback, EligibleAutoGufo, ExplicitPin, PreferredClass, PreferredDevice,
};

fn route(id: &str, class: RouteClass) -> EligibleRoute<'_> {
    EligibleRoute {
        target_id: id,
        model_id: id,
        class,
    }
}

const AUTO: RoutePreferences<'static> = RoutePreferences {
    device: None,
    model_pin: None,
};

fn selected(target: EligibleRoute<'_>, reason: SelectionReason) -> RouteDecision<'_> {
    RouteDecision::Selected { target, reason }
}

#[test]
fn ordinary_eligibility_matrix() {
    // Deliberately opaque/misleading model IDs: execution class is not inferred.
    let cpu = route("npu-model", Cpu);
    let gpu = route("cpu-model", Gpu);
    let npu = route("gpu-model", Npu);
    for (routes, performance, saver) in [
        (
            &[cpu, gpu, npu][..],
            selected(gpu, PreferredClass),
            selected(npu, PreferredClass),
        ),
        (
            &[cpu, gpu],
            selected(gpu, PreferredClass),
            selected(cpu, CompatibleFallback),
        ),
        (
            &[cpu, npu],
            selected(npu, CompatibleFallback),
            selected(npu, PreferredClass),
        ),
        (
            &[cpu],
            selected(cpu, CompatibleFallback),
            selected(cpu, CompatibleFallback),
        ),
    ] {
        for (mode, expected) in [(Performance, performance), (PowerSaver, saver)] {
            assert_eq!(
                resolve_route(Some(mode), RoutingRole::Ordinary, AUTO, routes).decision,
                expected
            );
        }
    }
}

#[test]
fn eligibility_excludes_disabled_and_incompatible_routes_even_when_pinned() {
    let cpu = route("compatible-cpu", Cpu);
    let inventory = [
        (cpu, true, true),
        (route("disabled-gpu", Gpu), false, true),
        (route("incompatible-npu", Npu), true, false),
    ];
    // Fixtures for upstream admission to the eligible set, not an alternate
    // lane compatibility implementation. Both accelerators are physically present.
    let eligible: Vec<_> = inventory
        .iter()
        .filter_map(|(route, enabled, compatible)| (*enabled && *compatible).then_some(*route))
        .collect();
    for (preferences, expected_pin, expected_device) in [
        (AUTO, PinStatus::Unrequested, DeviceStatus::Auto),
        (
            RoutePreferences {
                device: Some(&ChatDevice::Gpu),
                model_pin: Some("disabled-gpu"),
            },
            PinStatus::Ineligible,
            DeviceStatus::Ineligible,
        ),
        (
            RoutePreferences {
                device: Some(&ChatDevice::Npu),
                model_pin: Some("incompatible-npu"),
            },
            PinStatus::Ineligible,
            DeviceStatus::Ineligible,
        ),
    ] {
        for mode in [Performance, PowerSaver] {
            let resolve = |routes: &[EligibleRoute<'static>]| {
                resolve_route(Some(mode), RoutingRole::Ordinary, preferences, routes)
            };
            assert_eq!(resolve(&eligible), resolve(&[cpu]));
            assert_eq!(
                resolve(&eligible),
                RouteResolution {
                    decision: selected(cpu, CompatibleFallback),
                    pin: expected_pin,
                    device: expected_device,
                }
            );
        }
    }
}

#[test]
fn class_ties_use_stable_route_ids_and_keep_the_same_reason() {
    let a = EligibleRoute {
        target_id: "a",
        model_id: "shared-model",
        class: Gpu,
    };
    let b = EligibleRoute {
        target_id: "b",
        ..a
    };
    for routes in [[b, a], [a, b]] {
        assert_eq!(
            resolve_route(Some(Performance), RoutingRole::Chat, AUTO, &routes).decision,
            selected(a, PreferredClass)
        );
        assert_eq!(
            resolve_route(
                Some(Performance),
                RoutingRole::Chat,
                RoutePreferences {
                    model_pin: Some("shared-model"),
                    ..AUTO
                },
                &routes
            )
            .decision,
            selected(a, ExplicitPin)
        );
    }
}

#[test]
fn explicit_model_and_device_follow_startup_fallback_precedence() {
    let cpu = route("cpu-pin", Cpu);
    let gpu = route("gpu-auto", Gpu);
    let resolve = |device: &ChatDevice, routes: &[EligibleRoute<'static>]| {
        resolve_route(
            Some(Performance),
            RoutingRole::Chat,
            RoutePreferences {
                device: Some(device),
                model_pin: Some(cpu.model_id),
            },
            routes,
        )
    };
    assert_eq!(
        resolve(&ChatDevice::Auto, &[gpu, cpu]),
        RouteResolution {
            decision: selected(cpu, ExplicitPin),
            pin: PinStatus::Honored,
            device: DeviceStatus::Auto,
        }
    );
    assert_eq!(
        resolve(&ChatDevice::Gpu, &[gpu, cpu]),
        RouteResolution {
            decision: selected(gpu, PreferredDevice),
            pin: PinStatus::ConflictsWithPreferredDevice,
            device: DeviceStatus::Honored,
        }
    );
    assert_eq!(
        resolve(&ChatDevice::Gpu, &[cpu]),
        RouteResolution {
            decision: selected(cpu, ExplicitPin),
            pin: PinStatus::Honored,
            device: DeviceStatus::Ineligible,
        }
    );
    assert_eq!(
        resolve(&ChatDevice::Gpu, &[gpu]),
        RouteResolution {
            decision: selected(gpu, PreferredDevice),
            pin: PinStatus::Ineligible,
            device: DeviceStatus::Honored,
        }
    );
    assert_eq!(
        resolve(&ChatDevice::Gpu, &[]),
        RouteResolution {
            decision: RouteDecision::NoEligibleRoute,
            pin: PinStatus::Ineligible,
            device: DeviceStatus::Ineligible,
        }
    );
}

#[test]
fn eligible_auto_gufo_is_a_performance_preference_but_never_npu_only() {
    let gufo = route(GUFO, GpuWithXdna);
    let gpu = route("A-GPU-chat", Gpu);
    let npu = route("NPU-chat", Npu);
    let cpu = route("CPU-chat", Cpu);
    let all = [gpu, npu, cpu, gufo];
    let resolve = |mode, preferences, eligible: &[EligibleRoute<'static>]| {
        resolve_route(Some(mode), RoutingRole::Chat, preferences, eligible)
    };
    assert_eq!(
        resolve(Performance, AUTO, &all).decision,
        selected(gufo, EligibleAutoGufo)
    );
    assert_eq!(
        resolve(Performance, AUTO, &[gpu, npu, cpu]).decision,
        selected(gpu, PreferredClass)
    );
    assert_eq!(
        resolve(PowerSaver, AUTO, &all).decision,
        selected(npu, PreferredClass)
    );
    assert_eq!(
        resolve(PowerSaver, AUTO, &[gufo, cpu]).decision,
        selected(cpu, CompatibleFallback)
    );
    assert_eq!(
        resolve(
            Performance,
            RoutePreferences {
                model_pin: Some(gpu.model_id),
                ..AUTO
            },
            &all
        )
        .decision,
        selected(gpu, ExplicitPin)
    );
    assert_eq!(
        resolve(
            PowerSaver,
            RoutePreferences {
                model_pin: Some(GUFO),
                ..AUTO
            },
            &all
        )
        .decision,
        RouteDecision::Deferred {
            role: RoutingRole::Chat,
            reason: SaverDeferral::ExplicitGpuRequest
        }
    );
    // The exact model ID alone never converts a GPU route into a combined route.
    assert_eq!(
        resolve(Performance, AUTO, &[gpu, route(GUFO, Gpu)]).decision,
        selected(gpu, PreferredClass)
    );
}

#[test]
fn gpu_only_saver_policy_is_deferred_without_enabling_or_replacing_a_lane() {
    let gpu = route("gpu", Gpu);
    let cpu = route("cpu", Cpu);
    for role in [
        RoutingRole::Chat,
        RoutingRole::Ordinary,
        RoutingRole::HqEmbeddingWrite,
        RoutingRole::HqEmbeddingQuery,
    ] {
        let resolve = |mode, preferences, eligible: &[EligibleRoute<'static>]| {
            resolve_route(Some(mode), role, preferences, eligible)
        };
        assert_eq!(
            resolve(PowerSaver, AUTO, &[gpu]).decision,
            RouteDecision::Deferred {
                role,
                reason: SaverDeferral::NoOrdinarySaverRoute
            }
        );
        assert_eq!(
            resolve(
                PowerSaver,
                RoutePreferences {
                    device: Some(&ChatDevice::Gpu),
                    ..AUTO
                },
                &[cpu, gpu]
            )
            .decision,
            RouteDecision::Deferred {
                role,
                reason: SaverDeferral::ExplicitGpuRequest
            }
        );
        assert_eq!(
            resolve(PowerSaver, AUTO, &[]).decision,
            RouteDecision::NoEligibleRoute
        );
        assert_eq!(
            resolve(Performance, AUTO, &[gpu]).decision,
            selected(gpu, PreferredClass)
        );
    }
}

#[test]
fn no_opt_in_returns_legacy_without_manually_selecting_a_target() {
    let gpu = route("gpu", Gpu);
    assert_eq!(
        resolve_route(None, RoutingRole::Chat, AUTO, &[gpu]).decision,
        RouteDecision::Legacy
    );
}
