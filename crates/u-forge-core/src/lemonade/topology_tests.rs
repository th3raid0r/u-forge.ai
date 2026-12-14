use serde_json::json;

use super::*;
use crate::{
    KnowledgeGraph,
    lemonade::{InstalledBackend, LoadedModel},
};

fn fixture(devices: Value) -> LemonadeServerCatalog {
    let raw = json!({ "devices": devices });
    let amd = AmdDevices::from_system_info(&raw);
    let model = |id: &str, recipe: &str, label: &str| CatalogModel {
        id: id.into(),
        recipe: recipe.into(),
        labels: [label.into()].into(),
        downloaded: true,
        ..Default::default()
    };
    let backend = |recipe: &str, backend: &str, devices: &[&str]| InstalledBackend {
        recipe: recipe.into(),
        backend: backend.into(),
        state: "installed".into(),
        devices: devices.iter().map(|device| (*device).into()).collect(),
        ..Default::default()
    };
    LemonadeServerCatalog {
        base_url: "https://serving-host.example/v1".into(),
        server_version: Some("2026.50.10".into()),
        topology_observation: TopologyObservation::from_system_info(&raw, &amd)
            .with_context(LemonadeOwnership::External, Instant::now()),
        amd_devices: amd,
        models: vec![
            model("embedding", "llamacpp", "embeddings"),
            model("Qwen4-35B-A3B-Gufo", "gufo", "chat"),
            model("gemma-4-E4B-it-Loom", "loom", "chat"),
        ],
        backends: vec![
            backend("llamacpp", "cpu", &["cpu"]),
            backend("llamacpp", "rocm", &["amd_gpu"]),
            backend("llamacpp", "vulkan", &["amd_gpu", "cpu"]),
            backend("llamacpp", "cuda", &["nvidia_gpu"]),
            backend("llamacpp", "metal", &["metal"]),
            backend("gufo", "rocm", &["amd_gpu"]),
            backend("loom", "hrx", &["amd_gpu"]),
        ],
        ..Default::default()
    }
}

fn embed<'a>(catalog: &'a LemonadeServerCatalog, backend: &'a str) -> TargetEligibility<'a> {
    catalog
        .topology()
        .assess("embedding", Capability::Embedding, backend)
}

fn gufo(catalog: &LemonadeServerCatalog) -> TargetEligibility<'_> {
    catalog
        .topology()
        .assess("Qwen4-35B-A3B-Gufo", Capability::TextGeneration, "rocm")
}

fn memory(target: &ExecutionTarget<'_>) -> BTreeSet<MemoryFabric> {
    target
        .placement
        .possible_fabrics
        .iter()
        .map(|fabric| fabric.memory.clone())
        .collect()
}

#[test]
fn installed_flm_engine_does_not_imply_standalone_speech_or_cached_weights() {
    let mut catalog = fixture(json!({"amd_npu":{"available":true,"family":"XDNA2"}}));
    catalog.backends.push(InstalledBackend {
        recipe: "flm".into(),
        backend: "npu".into(),
        devices: vec!["amd_npu".into()],
        state: "installed".into(),
        ..Default::default()
    });
    catalog.models.push(CatalogModel {
        id: "speech".into(),
        recipe: "flm".into(),
        labels: ["audio".into(), "chat".into(), "chat-transcription".into()].into(),
        downloaded: true,
        ..Default::default()
    });
    let assess = |catalog: &LemonadeServerCatalog| {
        catalog
            .topology()
            .assess("speech", Capability::Transcription, "npu")
            .reasons
    };
    assert_eq!(assess(&catalog), [Ineligibility::CapabilityNotAdvertised]);

    let speech = catalog.models.last_mut().unwrap();
    speech.labels = ["transcription".into()].into();
    speech.downloaded = false;
    assert_eq!(assess(&catalog), [Ineligibility::WeightsNotDownloaded]);

    catalog.models.last_mut().unwrap().downloaded = true;
    assert!(assess(&catalog).is_empty());
}

#[test]
fn cpu_only_remains_serially_eligible_and_facts_are_independent() {
    let mut catalog = fixture(json!({"cpu":{"available":true,"family":"x86_64"}}));
    let report = embed(&catalog, "cpu");
    assert!(report.eligible_for_serial());
    let target = report.target.unwrap();
    assert_eq!(memory(&target), [MemoryFabric::HostRam].into());
    assert_eq!(
        target.candidate_devices[0].instance,
        DeviceInstance::HostCpu
    );
    assert_eq!(
        target.claim.limitation(),
        BindingLimitation::ModelNameRouting
    );

    catalog.models[0].downloaded = false;
    catalog.backends[0].state = "installable".into();
    let report = catalog
        .topology()
        .assess("embedding", Capability::Reranking, "cpu");
    assert_eq!(report.backend_state, BackendState::Installable);
    assert_eq!(report.downloaded, Some(false));
    assert_eq!(report.target.unwrap().candidate_devices.len(), 1);
    assert_eq!(
        report.reasons,
        [
            Ineligibility::CapabilityNotAdvertised,
            Ineligibility::WeightsNotDownloaded,
            Ineligibility::BackendNotInstalled
        ]
    );
}

#[test]
fn auto_chat_policy_uses_eligible_gufo_only_as_a_combined_route() {
    use crate::routing_policy::{
        EligibleRoute, ManualRoutingPreference, RouteClass, RouteDecision, RoutePreferences,
        RoutingRole, SaverDeferral, SelectionReason, resolve_route,
    };

    let gpu = json!({"available": true, "family": "gfx1151", "integrated": true});
    let xdna = json!({"available": true, "family": "XDNA2"});
    for (devices, preferred) in [
        (
            json!({"amd_gpu": [gpu], "amd_npu": xdna}),
            Some((
                "Qwen4-35B-A3B-Gufo",
                RouteClass::GpuWithXdna,
                SelectionReason::EligibleAutoGufo,
            )),
        ),
        (
            json!({"amd_gpu": [gpu]}),
            Some((
                "gemma-4-E4B-it-Loom",
                RouteClass::Gpu,
                SelectionReason::PreferredClass,
            )),
        ),
        (json!({"amd_npu": xdna}), None),
    ] {
        let catalog = fixture(devices);
        assert!(!catalog.has_installed_backend("flm", "npu"));
        let mut eligible = Vec::new();
        let report = gufo(&catalog);
        if report.eligible_for_serial() {
            let target = report.target.unwrap();
            assert_eq!(
                target.required_devices,
                &[DeviceKind::AmdGpu, DeviceKind::XdnaNpu]
            );
            eligible.push(EligibleRoute {
                target_id: "z-combined",
                model_id: "Qwen4-35B-A3B-Gufo",
                class: RouteClass::GpuWithXdna,
            });
        }
        let loom =
            catalog
                .topology()
                .assess("gemma-4-E4B-it-Loom", Capability::TextGeneration, "hrx");
        if loom.eligible_for_serial() {
            eligible.push(EligibleRoute {
                target_id: "a-gpu",
                model_id: "gemma-4-E4B-it-Loom",
                class: RouteClass::Gpu,
            });
        }
        let resolve = |mode| {
            resolve_route(
                Some(mode),
                RoutingRole::Chat,
                RoutePreferences::default(),
                &eligible,
            )
            .decision
        };
        match preferred {
            Some((model_id, class, reason)) => {
                let RouteDecision::Selected {
                    target,
                    reason: selected_reason,
                } = resolve(ManualRoutingPreference::Performance)
                else {
                    panic!("expected an eligible Performance route");
                };
                assert_eq!(
                    (target.model_id, target.class, selected_reason),
                    (model_id, class, reason)
                );
                assert_eq!(
                    resolve(ManualRoutingPreference::PowerSaver),
                    RouteDecision::Deferred {
                        role: RoutingRole::Chat,
                        reason: SaverDeferral::NoOrdinarySaverRoute,
                    }
                );
            }
            None => {
                assert_eq!(
                    resolve(ManualRoutingPreference::Performance),
                    RouteDecision::NoEligibleRoute
                );
                assert_eq!(
                    resolve(ManualRoutingPreference::PowerSaver),
                    RouteDecision::NoEligibleRoute
                );
            }
        }
    }
}

#[test]
fn gufo_needs_gpu_and_xdna_but_not_flm_and_unified_claim_is_deduplicated() {
    let cpu = json!({ "available": true, "name": "AMD RYZEN AI MAX+ 395" });
    let gpu = json!({ "available":true, "family":"gfx1151", "name":"AMD Radeon 8060S", "integrated":true, "pci_bus_id":"0000:c3:00.0", "hip_index":0, "vram_gb":0.5, "virtual_mem_gb":124.0 });
    let npu = json!({ "available":true, "family":"XDNA2" });
    let catalog = fixture(json!({ "cpu":cpu, "amd_gpu":[gpu], "amd_npu":npu }));
    assert!(!catalog.has_installed_backend("flm", "npu"));
    let report = gufo(&catalog);
    assert!(report.eligible_for_serial());
    let target = report.target.unwrap();
    assert_eq!(
        target.required_devices,
        &[DeviceKind::AmdGpu, DeviceKind::XdnaNpu]
    );
    assert_eq!(target.candidate_devices.len(), 2);
    assert_eq!(memory(&target), [MemoryFabric::HostRam].into());
    assert!(
        target
            .claim
            .conflicts_with(&embed(&catalog, "cpu").target.unwrap().claim)
    );
    // ROCm and Vulkan see the same reported adapter, not two pools.
    let rocm = embed(&catalog, "rocm").target.unwrap();
    let vulkan = embed(&catalog, "vulkan").target.unwrap();
    assert_eq!(rocm.candidate_devices[0], vulkan.candidate_devices[0]);
    assert_eq!(memory(&rocm), memory(&vulkan));

    let no_npu = fixture(
        json!({ "cpu":cpu, "amd_gpu":[gpu], "amd_npu":{"available":false, "family":"XDNA2"} }),
    );
    assert_eq!(
        gufo(&no_npu).reasons,
        [Ineligibility::MissingRequiredDevice(DeviceKind::XdnaNpu)]
    );
    let no_gpu = fixture(json!({ "cpu":cpu, "amd_npu":npu, "amd_gpu":[] }));
    assert!(
        gufo(&no_gpu)
            .reasons
            .contains(&Ineligibility::MissingRequiredDevice(DeviceKind::AmdGpu))
    );
    let unknown = fixture(
        json!({ "cpu":cpu, "amd_gpu":[{"available":true,"family":"gfx1151","vram_gb":64}], "amd_npu":npu }),
    );
    let target = gufo(&unknown).target.unwrap();
    assert_eq!(
        target.placement.evidence,
        PlacementEvidence::IncompleteInventory
    );
    assert!(
        target
            .claim
            .conflicts_with(&gufo(&catalog).target.unwrap().claim)
    );
}

#[test]
fn installed_backend_with_optional_update_is_usable_but_required_update_is_not() {
    let mut catalog = fixture(json!({"cpu":{"available":true}}));
    catalog.backends[0].state = "update_available".into();
    let report = embed(&catalog, "cpu");
    assert!(report.eligible_for_serial());
    assert_eq!(report.backend_state, BackendState::UpdateAvailable);
    catalog.backends[0].state = "update_required".into();
    let report = embed(&catalog, "cpu");
    assert_eq!(report.backend_state, BackendState::UpdateRequired);
    assert_eq!(report.reasons, [Ineligibility::BackendNotInstalled]);
}

#[test]
fn loom_does_not_infer_adapter_compatibility_from_amd_gpu_class() {
    let rx9060 = json!({"available":true,"integrated":false,"family":"gfx120X","name":"RX 9060 XT","vram_gb":16,"pci_bus_id":"0000:61:00.0"});
    let rx9070 = json!({"available":true,"integrated":false,"family":"gfx120X","name":"RX 9070 XT","vram_gb":16,"pci_bus_id":"0000:62:00.0"});
    let assess = |gpus| {
        let catalog = fixture(json!({"amd_gpu":gpus}));
        let report =
            catalog
                .topology()
                .assess("gemma-4-E4B-it-Loom", Capability::TextGeneration, "hrx");
        (
            report.eligible_for_serial(),
            report.target.unwrap().candidate_devices,
        )
    };
    let (eligible, devices) = assess(json!([rx9060]));
    assert!(!eligible);
    assert!(devices.is_empty());
    let (eligible, devices) = assess(json!([rx9060, rx9070]));
    assert!(eligible);
    assert_eq!(devices.len(), 1);
    assert_eq!(
        devices[0].instance,
        DeviceInstance::Adapter(AdapterId::PciBus("0000:62:00.0".into()))
    );
}

#[test]
fn legacy_igpu_device_class_only_matches_explicitly_integrated_gpu() {
    let mut catalog = fixture(json!({"amd_gpu":[
        {"available":true,"family":"gfx1151","integrated":true},
        {"available":true,"family":"gfx1201","integrated":false},
        {"available":true,"family":"unknown"}
    ]}));
    catalog.backends[1].devices = vec!["amd_igpu".into()];
    let report = embed(&catalog, "rocm");
    assert!(report.eligible_for_serial());
    let devices = report.target.unwrap().candidate_devices;
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].family, "gfx1151");
}

#[test]
fn apple_metal_reports_host_memory_not_a_second_pool() {
    let catalog = fixture(
        json!({"cpu":{"available":true,"family":"arm64"},"metal":{"available":true,"name":"Apple M4","vram_gb":32.0}}),
    );
    let report = embed(&catalog, "metal");
    assert!(report.eligible_for_serial());
    assert_eq!(
        memory(&report.target.unwrap()),
        [MemoryFabric::HostRam].into()
    );
}

#[test]
fn mixed_apu_and_discrete_gpu_do_not_prove_placement_for_a_split_load() {
    let mut catalog = fixture(json!({
        "cpu": {"available":true},
        "amd_gpu": [
            {"available":true,"integrated":true,"family":"gfx1151","pci_bus_id":"0000:c3:00.0","hip_index":1},
            {"available":true,"integrated":false,"family":"gfx1201","pci_bus_id":"0000:61:00.0","hip_index":0}
        ]
    }));
    catalog.max_models.insert("embedding".into(), 3);
    catalog.loaded.push(LoadedModel {
        model_name: "embedding".into(), recipe: "llamacpp".into(), model_type: "embedding".into(),
        device: "gpu".into(), // health does not describe where host-offloaded weights reside
        recipe_options: json!({"llamacpp_backend":"rocm","llamacpp_device":"ROCm0,ROCm1","llamacpp_args":"--gpu-layers 8 --tensor-split 1,1"}),
        ..Default::default()
    });
    let target = embed(&catalog, "rocm").target.unwrap();
    assert_eq!(
        target
            .resident_profile
            .as_ref()
            .unwrap()
            .requested_device_selector,
        Some("ROCm0,ROCm1")
    );
    assert_eq!(
        memory(&target),
        [
            MemoryFabric::HostRam,
            MemoryFabric::DedicatedVram(AdapterId::PciBus("0000:61:00.0".into()))
        ]
        .into()
    );
    for fabric in &target.placement.possible_fabrics {
        assert!(target.claim.conflicts_with_fabric(fabric));
    }
    assert!(
        embed(&catalog, "vulkan")
            .target
            .unwrap()
            .resident_profile
            .is_none()
    );
    // Even an unexpected duplicate health row cannot identify two instances.
    catalog.loaded.push(catalog.loaded[0].clone());
    assert!(
        embed(&catalog, "rocm")
            .target
            .unwrap()
            .resident_profile
            .is_none()
    );
}

#[test]
fn identical_discrete_cards_need_ids_not_names_ordinals_or_vram() {
    let catalog = fixture(json!({"cpu":{"available":true},"nvidia_gpu":[
        {"available":true,"name":"identical","index":0,"uuid":"GPU-aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa","vram_gb":32},
        {"available":true,"name":"identical","index":1,"uuid":"GPU-bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb","vram_gb":32}
    ]}));
    let target = embed(&catalog, "cuda").target.unwrap();
    assert_ne!(
        target.candidate_devices[0].instance,
        target.candidate_devices[1].instance
    );
    assert_eq!(memory(&target).len(), 3); // host + two candidate VRAM domains, still exclusive
    assert_eq!(
        target.placement.evidence,
        PlacementEvidence::DeviceClassOnly
    );
    let unknown = fixture(json!({"cpu":{"available":true},"nvidia_gpu":[
        {"available":true,"name":"identical","index":0,"vram_gb":32},
        {"available":true,"name":"identical","index":1,"vram_gb":32}
    ]}));
    let target = embed(&unknown, "cuda").target.unwrap();
    assert_eq!(
        target.placement.evidence,
        PlacementEvidence::IncompleteInventory
    );
    assert!(
        target
            .candidate_devices
            .iter()
            .all(|device| device.instance == DeviceInstance::Unidentified)
    );
    assert_eq!(memory(&target), [MemoryFabric::HostRam].into());
}

#[test]
fn missing_or_stale_external_inventory_does_not_use_client_hardware() {
    let mut catalog = fixture(json!(null));
    catalog.server_version = Some("other-release".into());
    assert_eq!(
        catalog.topology().ownership(),
        Some(LemonadeOwnership::External)
    );
    assert_eq!(
        catalog.topology().inventory_status(),
        InventoryStatus::Missing
    );
    let report = embed(&catalog, "cpu");
    assert!(!report.eligible_for_serial());
    let target = report.target.unwrap();
    assert_eq!(target.placement.evidence, PlacementEvidence::Unknown);
    assert_eq!(
        target.claim.server().api_base(),
        "https://serving-host.example/v1"
    );
    assert_eq!(
        target.claim.limitation(),
        BindingLimitation::UnverifiedServerContract
    );

    let mut stale = fixture(json!({"cpu":{"available":true}}));
    stale.topology_observation.snapshot_started_at =
        Some(Instant::now() - MAX_SNAPSHOT_AGE - Duration::from_secs(1));
    assert_eq!(stale.topology().inventory_status(), InventoryStatus::Stale);
    assert!(stale.topology().devices().is_empty());
    let report = embed(&stale, "cpu");
    assert_eq!(report.backend_state, BackendState::Stale);
    assert!(report.target.unwrap().claim.conflicts_with(&target.claim));
    let fresh = fixture(json!({"cpu":{"available":true}}));
    assert!(
        target
            .claim
            .conflicts_with_fabric(&fresh.topology().devices()[0].fabric.clone().unwrap())
    );
}

#[test]
fn no_inference_catalog_does_not_gate_graph_open() {
    let catalog = LemonadeServerCatalog::default();
    assert_eq!(
        embed(&catalog, "cpu").reasons,
        [Ineligibility::ModelNotListed]
    );
    let dir = tempfile::tempdir().unwrap();
    assert!(KnowledgeGraph::new(dir.path()).is_ok());
}
