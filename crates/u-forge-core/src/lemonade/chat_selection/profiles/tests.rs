use super::*;
use crate::lemonade::{
    CatalogModel, InstalledBackend, LemonadeOwnership, system_info::AmdDevices,
    topology::TopologyObservation,
};
use crate::routing_policy::ManualRoutingPreference::{Performance, PowerSaver};
use serde_json::json;
use std::time::{Duration, Instant};

fn fixture(cpu: bool, gpu: bool, npu: bool) -> LemonadeServerCatalog {
    let info = json!({"devices": {
        "cpu": {"available": cpu},
        "amd_gpu": [{"family":"gfx1151", "available": gpu}],
        "amd_npu": {"family":"XDNA2", "available": npu},
    }});
    let amd_devices = AmdDevices::from_system_info(&info);
    LemonadeServerCatalog {
        topology_observation: TopologyObservation::from_system_info(&info, &amd_devices)
            .with_context(LemonadeOwnership::External, Instant::now()),
        amd_devices,
        models: [("A", "llamacpp"), ("B", "llamacpp"), ("C", "flm")]
            .into_iter()
            .map(|(id, recipe)| model(id, recipe))
            .collect(),
        backends: [
            ("llamacpp", "cpu", vec!["cpu"]),
            ("llamacpp", "vulkan", vec!["amd_gpu", "cpu"]),
            ("flm", "npu", vec!["amd_npu"]),
            ("gufo", "rocm", vec!["amd_gpu"]),
            ("loom", "hrx", vec!["amd_gpu"]),
        ]
        .into_iter()
        .map(|(recipe, backend, devices)| InstalledBackend {
            recipe: recipe.into(),
            backend: backend.into(),
            state: "installed".into(),
            devices: devices.into_iter().map(String::from).collect(),
            ..Default::default()
        })
        .collect(),
        ..Default::default()
    }
}

fn model(id: &str, recipe: &str) -> CatalogModel {
    CatalogModel {
        id: id.into(),
        recipe: recipe.into(),
        labels: ["chat".into()].into(),
        downloaded: true,
        ..Default::default()
    }
}

#[test]
fn presets_rank_only_proven_devices_and_keep_cpu_beside_gpu() {
    use RouteClass::{Cpu, Gpu, Npu};
    let config = AppConfig::default();
    for (cpu, gpu, npu, performance, saver) in [
        (true, true, true, Some(Gpu), Some(Npu)),
        (true, true, false, Some(Gpu), Some(Cpu)),
        (true, false, true, Some(Npu), Some(Npu)),
        (true, false, false, Some(Cpu), Some(Cpu)),
        (false, true, false, Some(Gpu), None),
        (false, false, false, None, None),
    ] {
        let profiles = ChatProfiles::from_catalog(&fixture(cpu, gpu, npu), &config);
        let class = |mode| profiles.recommend(mode, &config.chat).map(|p| p.class);
        assert_eq!(
            (class(Performance), class(PowerSaver)),
            (performance, saver)
        );
        assert_eq!(
            profiles
                .choices()
                .iter()
                .any(|p| p.model == "A" && p.class == Cpu),
            cpu
        );
    }
}

#[test]
fn policy_resolves_full_load_profiles_and_reports_constraints() {
    use RouteClass::{Cpu, Gpu, Npu};
    for (cpu, gpu, npu, performance, saver) in [
        (true, true, true, Some(Gpu), Some(Npu)),
        (true, true, false, Some(Gpu), Some(Cpu)),
        (true, false, true, Some(Npu), Some(Npu)),
        (true, false, false, Some(Cpu), Some(Cpu)),
        (false, true, false, Some(Gpu), None),
        (false, false, false, None, None),
    ] {
        let mut config = AppConfig::default();
        let catalog = fixture(cpu, gpu, npu);
        config.initialize_hardware_profile(&catalog);
        let profiles = ChatProfiles::from_catalog(&catalog, &config);
        let selector = ModelSelector::new(&catalog, &config.models, &config.embedding);
        for (mode, expected) in [(Performance, performance), (PowerSaver, saver)] {
            let selection = profiles.resolve(mode, &config.chat);
            assert_eq!(selection.profile.map(|p| p.class), expected);
            if let Some(profile) = selection.profile {
                let model = profile.selected_model(&selector).unwrap();
                assert_eq!(model.model_id, profile.model);
                assert_eq!(
                    model.backend.as_deref(),
                    match profile.class {
                        Cpu => Some("cpu"),
                        Gpu => Some("vulkan"),
                        Npu => None,
                        _ => unreachable!(),
                    }
                );
            }
        }
    }

    let mut config = AppConfig::default();
    let mut catalog = fixture(true, true, true);
    catalog.models.push(model(super::super::GUFO, "gufo"));
    let profiles = ChatProfiles::from_catalog(&catalog, &config);
    assert_eq!(
        profiles
            .resolve(Performance, &config.chat)
            .profile
            .unwrap()
            .class,
        RouteClass::GpuWithXdna
    );
    config.chat.cpu.model = Some("B".into());
    config.chat.preferred_device = ChatDevice::Cpu;
    let chosen = profiles.resolve(Performance, &config.chat).profile.unwrap();
    assert_eq!((chosen.class, chosen.model.as_str()), (Cpu, "B"));
    config.chat.preferred_device = ChatDevice::Gpu;
    assert!(profiles.resolve(PowerSaver, &config.chat).profile.is_none());
    config.chat.preferred_device = ChatDevice::Auto;
    config.chat.gpu.model = Some(super::super::GUFO.into());
    assert!(profiles.resolve(PowerSaver, &config.chat).profile.is_none());
    config.chat.gpu.model = Some("missing".into());
    let fallback = profiles.resolve(PowerSaver, &config.chat);
    assert_eq!(fallback.profile.unwrap().class, Npu);
    assert!(fallback.reason.contains("unavailable"));
    assert_eq!(config.chat.gpu.model.as_deref(), Some("missing"));
    config.chat.gpu.model = Some("A".into());
    let selected = profiles.resolve(PowerSaver, &config.chat).profile.unwrap();
    assert_eq!((selected.class, selected.model.as_str()), (Cpu, "A"));
}

#[test]
fn presets_honor_per_device_pins_and_combined_requirements() {
    let mut config = AppConfig::default();
    config.models.llm_model_preferences = vec!["B".into()];
    config.chat.cpu.model = Some("A".into());
    let mut catalog = fixture(true, true, true);
    catalog.backends.retain(|b| b.recipe != "flm");
    let profiles = ChatProfiles::from_catalog(&catalog, &config);
    assert_eq!(
        profiles.recommend(Performance, &config.chat).unwrap().model,
        "B"
    );
    assert_eq!(
        profiles.recommend(PowerSaver, &config.chat).unwrap().model,
        "A"
    );
    catalog.models.push(model(super::super::GUFO, "gufo"));
    catalog.models.push(model(super::super::LOOM, "loom"));
    let profiles = ChatProfiles::from_catalog(&catalog, &config);
    assert_eq!(
        profiles.recommend(Performance, &config.chat).unwrap().class,
        RouteClass::GpuWithXdna
    );
    assert_eq!(
        profiles.recommend(PowerSaver, &config.chat).unwrap().class,
        RouteClass::Cpu
    );
    config.chat.gpu.model = Some("A".into());
    assert_eq!(
        profiles.recommend(Performance, &config.chat).unwrap().model,
        "A"
    );
    config.chat.gpu.model = None;
    let mut no_xdna = fixture(true, true, false);
    no_xdna.models = catalog.models;
    let profiles = ChatProfiles::from_catalog(&no_xdna, &config);
    assert!(!profiles.choices().iter().any(|p| p.recipe == "gufo"));
    assert_eq!(
        profiles.recommend(Performance, &config.chat).unwrap().model,
        super::super::LOOM
    );
}

#[test]
fn optional_updates_follow_picker_resolution_but_required_updates_block_choices() {
    let mut config = AppConfig::default();
    config.chat.npu.model = Some("C".into());
    let mut catalog = fixture(true, true, true);
    catalog.models.push(model(super::super::GUFO, "gufo"));
    catalog.models.push(model(super::super::LOOM, "loom"));
    for backend in &mut catalog.backends {
        backend.state = "update_available".into();
    }
    let profiles = ChatProfiles::from_catalog(&catalog, &config);
    for recipe in ["flm", "gufo", "loom"] {
        assert!(
            profiles.choices().iter().any(|p| p.recipe == recipe),
            "{recipe}"
        );
    }
    assert_eq!(
        profiles.recommend(PowerSaver, &config.chat).unwrap().model,
        "C"
    );
    for backend in &mut catalog.backends {
        backend.state = "update_required".into();
    }
    assert!(
        ChatProfiles::from_catalog(&catalog, &config)
            .choices()
            .is_empty()
    );
}

#[test]
fn optional_cpu_update_only_offers_gguf_when_the_picker_would_use_cpu() {
    for (gpu, expected) in [(false, "cpu"), (true, "vulkan")] {
        let mut config = AppConfig::default();
        config.chat.preferred_device = ChatDevice::Cpu;
        config.chat.cpu.model = Some("A".into());
        let mut catalog = fixture(true, gpu, false);
        catalog.backends.retain(|b| b.backend != "vulkan" || gpu);
        catalog
            .backends
            .iter_mut()
            .find(|b| b.backend == "cpu")
            .unwrap()
            .state = "update_available".into();
        let profiles = ChatProfiles::from_catalog(&catalog, &config);
        let saver = profiles.recommend(PowerSaver, &config.chat);
        assert_eq!(saver.map(|p| p.model.as_str()), (!gpu).then_some("A"));
        let selected = ModelSelector::new(&catalog, &config.models, &config.embedding)
            .chat_picker_models(&config.chat.preferred_device)
            .into_iter()
            .find(|m| Some(&m.model_id) == config.chat.active_device_config().model.as_ref())
            .unwrap();
        assert_eq!(selected.backend.as_deref(), Some(expected));
        assert!(
            profiles
                .choices()
                .iter()
                .filter(|p| p.model == "A")
                .all(|p| p.backend == expected)
        );
    }
}

#[test]
fn no_guesses_from_weights_slots_or_expired_inventory() {
    let config = AppConfig::default();
    let empty = |catalog| {
        assert!(
            ChatProfiles::from_catalog(catalog, &config)
                .choices()
                .is_empty()
        )
    };
    let mut catalog = fixture(true, true, true);
    catalog.models[0].downloaded = false;
    catalog.models[1].labels.clear();
    catalog.models.push(model("other", "unknown"));
    catalog
        .backends
        .iter_mut()
        .find(|b| b.recipe == "flm")
        .unwrap()
        .state = "installable".into();
    empty(&catalog);
    let mut catalog = fixture(true, true, true);
    catalog.backends.clear();
    empty(&catalog);
    let mut catalog = fixture(true, true, true);
    catalog.topology_observation = catalog.topology_observation.with_context(
        LemonadeOwnership::External,
        Instant::now() - Duration::from_secs(60),
    );
    empty(&catalog);
    empty(&LemonadeServerCatalog::default());
}
