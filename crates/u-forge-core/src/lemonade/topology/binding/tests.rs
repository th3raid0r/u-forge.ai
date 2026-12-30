use super::*;

fn claim(name: &str, recipe: &str, device: &str, placement: WorkerPlacement) -> FabricClaim {
    let server = ServerScope("http://localhost:80/v1".into());
    let key = LoadedProfileKey {
        model_id: name.into(),
        checkpoint: Some("weights".into()),
        recipe: recipe.into(),
        backend: (recipe == "llamacpp")
            .then(|| if device == "cpu" { "cpu" } else { "vulkan" }.into()),
        device: Some(device.into()),
        load_options: Default::default(),
        reasoning: None,
    };
    let row = LoadedModelEntry {
        device: device.into(),
        ..Default::default()
    };
    let Ok(fabrics) = placement.fabrics(&server, &row, &key) else {
        return FabricClaim::ServerExclusive {
            server,
            limitation: Limit::UnknownPlacement,
        };
    };
    FabricClaim::Resident(Arc::new(ResidentBinding {
        server,
        discovery: 1,
        operation: Capability::TextGeneration,
        key,
        registration: format!("user.{name}"),
        public: name.into(),
        worker: placement.incarnation,
        backend_url: format!("http://{name}"),
        options: serde_json::Value::Null,
        loaded_context: None,
        kind: "llm".into(),
        slots: 3,
        fabrics,
    }))
}

#[test]
fn claims_require_complete_device_evidence_and_union_material_traffic() {
    let host = MemoryFabric::HostRam;
    let card = |bus: &str| MemoryFabric::DedicatedVram(AdapterId::PciBus(bus.into()));
    let gpu = card("0000:0A:00.0");
    let npu = card("0000:02:00.0");
    let placement = |worker: &str, gpu, npu, host_staging| WorkerPlacement {
        incarnation: worker.into(),
        gpu,
        npu,
        host_staging,
    };
    let cpu = claim(
        "cpu",
        "llamacpp",
        "cpu",
        placement("A", vec![], vec![], false),
    );
    let discrete = claim(
        "gpu",
        "llamacpp",
        "gpu",
        placement("B", vec![gpu.clone()], vec![], false),
    );
    let accelerator = claim(
        "npu",
        "flm",
        "npu",
        placement("C", vec![], vec![npu.clone()], false),
    );
    assert!(!cpu.conflicts_with(&discrete));
    assert!(!cpu.conflicts_with(&accelerator));
    assert!(!discrete.conflicts_with(&accelerator));
    for shared in [
        claim(
            "integrated",
            "llamacpp",
            "gpu",
            placement("i", vec![host.clone()], vec![], false),
        ),
        claim(
            "xdna",
            "flm",
            "npu",
            placement("x", vec![], vec![host.clone()], false),
        ),
        claim(
            "staged",
            "flm",
            "npu",
            placement("s", vec![], vec![npu.clone()], true),
        ),
        claim(
            "offloaded",
            "llamacpp",
            "gpu",
            placement("o", vec![gpu.clone()], vec![], true),
        ),
        claim(
            "alias",
            "llamacpp",
            "gpu",
            placement("A", vec![gpu.clone()], vec![], false),
        ),
    ] {
        assert!(cpu.conflicts_with(&shared));
    }
    let combined = claim(
        "split",
        "gufo",
        "gpu",
        placement("D", vec![card("0000:0a:00.0")], vec![npu], false),
    );
    assert!(discrete.conflicts_with(&combined));
    assert!(accelerator.conflicts_with(&combined));
    assert!(!cpu.conflicts_with(&combined));
    let unified = claim(
        "unified",
        "gufo",
        "gpu|npu",
        placement("E", vec![host.clone()], vec![host], false),
    );
    assert!(cpu.conflicts_with(&unified));
    let FabricClaim::Resident(binding) = unified else {
        panic!()
    };
    assert_eq!(binding.fabrics().len(), 1);
    for unknown in [
        claim(
            "missing-xdna",
            "gufo",
            "gpu",
            placement("F", vec![gpu], vec![], false),
        ),
        claim(
            "unknown",
            "flm",
            "npu",
            placement("G", vec![], vec![], false),
        ),
        claim(
            "ordinal",
            "llamacpp",
            "gpu",
            placement("H", vec![card("Vulkan0")], vec![], false),
        ),
    ] {
        assert_eq!(unknown.limitation(), Limit::UnknownPlacement);
        assert!(unknown.conflicts_with(&cpu));
        assert!(unknown.conflicts_with(&discrete));
    }
}
