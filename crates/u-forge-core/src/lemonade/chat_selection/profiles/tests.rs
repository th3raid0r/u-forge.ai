mod capacity;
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
fn flm_chat_depends_on_the_serving_catalog_not_embedding_weights_or_ownership() {
    let mut config = AppConfig::default();
    config.chat.preferred_device = ChatDevice::Npu;
    let chat = "gemma4-it-e4b-FLM";
    config.chat.npu.model = Some(chat.into());
    for owner in [LemonadeOwnership::Embedded, LemonadeOwnership::External] {
        let mut catalog = fixture(true, true, true);
        catalog.topology_observation = catalog
            .topology_observation
            .with_context(owner, Instant::now());
        catalog.models[2].id = chat.into();
        catalog.models[2].downloaded = false;
        let mut embed = model("embed-gemma-300m-FLM", "flm");
        embed.labels = ["embeddings".into()].into();
        catalog.models.push(embed);
        let profiles = ChatProfiles::from_catalog(&catalog, &config);
        let fallback = profiles.resolve(PowerSaver, &config.chat);
        assert!(fallback.profile.is_none());
        assert!(fallback.reason.contains("FLM chat weights"), "{fallback:?}");
        let auto = ChatConfig::default();
        assert_eq!(
            profiles.resolve(Performance, &auto).reason,
            "Automatic selection."
        );
        assert!(
            profiles
                .resolve(PowerSaver, &auto)
                .reason
                .contains("FLM chat weights")
        );

        let mut isolated = catalog.clone();
        isolated.models.retain(|m| m.recipe == "flm");
        let profiles = ChatProfiles::from_catalog(&isolated, &config);
        let unavailable = profiles.resolve(Performance, &auto);
        assert!(unavailable.profile.is_none());
        assert!(unavailable.reason.contains("FLM chat weights"));

        // A different downloaded FLM model must not obscure the missing pin.
        catalog.models.push(model("alternate", "flm"));
        let profiles = ChatProfiles::from_catalog(&catalog, &config);
        let alternate = profiles.resolve(Performance, &config.chat);
        assert!(alternate.profile.is_none());
        assert!(alternate.reason.contains("FLM chat weights"));

        catalog.models[2].downloaded = true;
        let profiles = ChatProfiles::from_catalog(&catalog, &config);
        let selected = profiles.resolve(Performance, &config.chat);
        assert_eq!(selected.reason, "Pinned model.");
        let selector = ModelSelector::new(&catalog, &config.models, &config.embedding);
        let model = selected.profile.unwrap().selected_model(&selector).unwrap();
        assert_eq!(
            (model.model_id.as_str(), model.recipe.as_str()),
            (chat, "flm")
        );
        assert!(model.backend.is_none());
    }
}

#[test]
fn flm_discovery_failures_do_not_masquerade_as_missing_weights() {
    let mut config = AppConfig::default();
    config.chat.preferred_device = ChatDevice::Npu;
    let mut catalog = fixture(true, false, false);
    let reason = |catalog: &LemonadeServerCatalog| {
        let profiles = ChatProfiles::from_catalog(catalog, &config);
        let resolved = profiles.resolve(Performance, &config.chat);
        assert!(
            resolved.profile.is_none(),
            "NPU-only restriction must survive discovery failure"
        );
        resolved.reason
    };
    assert!(reason(&catalog).contains("XDNA"));
    catalog.backends[2].state = "update_required".into();
    assert!(reason(&catalog).contains("Update"));
    catalog.backends[2].state = "installable".into();
    assert!(reason(&catalog).contains("Install"));
    catalog.backends[2].state = "installed".into();
    catalog.backends[2].devices.clear();
    assert!(reason(&catalog).contains("system-info"));
    catalog.backends.clear();
    let profiles = ChatProfiles::from_catalog(&catalog, &config);
    let partial = profiles.resolve(Performance, &config.chat);
    assert!(partial.profile.is_none());
    assert!(partial.reason.contains("Incomplete"));
    catalog.diagnostics.system_info = Some("private endpoint and body".into());
    let profiles = ChatProfiles::from_catalog(&catalog, &config);
    let resolved = profiles.resolve(Performance, &config.chat);
    assert!(resolved.profile.is_none());
    assert!(resolved.reason.contains("system-info"));
    assert!(!resolved.reason.contains("private"));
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
    config.chat.gpu.model = Some(super::super::GUFO.into());
    assert_eq!(
        profiles
            .resolve(PowerSaver, &config.chat)
            .profile
            .unwrap()
            .class,
        RouteClass::GpuWithXdna
    );
    config.chat.preferred_device = ChatDevice::Auto;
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
    config.models.chat_lineup =
        crate::config::ChatLineup::try_from(vec![super::super::GUFO.into(), "A".into()]).unwrap();
    let profiles = ChatProfiles::from_catalog(&no_xdna, &config);
    assert!(!profiles.choices().iter().any(|p| p.recipe == "gufo"));
    assert_eq!(
        profiles
            .resolve(Performance, &config.chat)
            .profile
            .unwrap()
            .model,
        "A"
    );
    config.models.chat_lineup = Default::default();
    let profiles = ChatProfiles::from_catalog(&no_xdna, &config);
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
fn picker_exposes_both_gguf_targets_and_pending_gufo_only_with_xdna() {
    use crate::{
        config::{ExactSelection, ExecutionTarget},
        lemonade::selector::retrieval::selection_targets,
    };
    let mut config = AppConfig::default();
    config.chat.routing_preference = Some(PowerSaver);
    for xdna in [false, true] {
        let mut catalog = fixture(true, true, xdna);
        let mut pending = model(super::super::GUFO, "gufo");
        pending.downloaded = false;
        pending.checkpoint = "gufo-weights".into();
        catalog.models.push(pending);
        let choices = selection_targets(&catalog, &config, Capability::TextGeneration);
        for target in [ExecutionTarget::Gpu, ExecutionTarget::Cpu] {
            assert!(choices.contains(&ExactSelection {
                model: "A".into(),
                target
            }));
        }
        assert_eq!(
            choices
                .iter()
                .any(|s| s.model == super::super::GUFO && s.target == ExecutionTarget::Gpu),
            xdna
        );
        assert!(
            !ChatProfiles::from_catalog(&catalog, &config)
                .choices()
                .iter()
                .any(|p| p.model == super::super::GUFO)
        );
    }
}

#[test]
fn prefer_ready_uses_activation_evidence_only_for_unpinned_auto() {
    let mut catalog = fixture(true, true, true);
    for m in &mut catalog.models {
        m.checkpoint = m.id.clone();
    }
    catalog.models[0].downloaded = false;
    let mut config = AppConfig::default();
    config.models.llm_model_preferences = vec!["A".into(), "B".into()];
    let target = |catalog: &LemonadeServerCatalog, config: &AppConfig| {
        ChatProfiles::acquisition_target(catalog, config).map(|p| (p.model, p.class))
    };
    let gpu_a = Some(("A".into(), RouteClass::Gpu));
    assert_eq!(target(&catalog, &config), gpu_a);
    config.workload.auto_chat = AutoChat::PreferReady;
    let profiles = ChatProfiles::from_catalog(&catalog, &config);
    assert_eq!(
        profiles.configured_target(),
        profiles.resolve(Performance, &config.chat).profile
    );
    assert_eq!(
        target(&catalog, &config),
        Some(("B".into(), RouteClass::Gpu))
    );
    config.chat.gpu.model = Some("A".into());
    assert_eq!(target(&catalog, &config), gpu_a); // model-only legacy pin
    config.chat.preferred_device = ChatDevice::Gpu;
    assert_eq!(target(&catalog, &config), gpu_a);
    config.chat.gpu.model = None;
    assert_eq!(target(&catalog, &config), gpu_a); // device-only legacy choice
    config.chat.preferred_device = ChatDevice::Auto;
    catalog.diagnostics.blocked_acquisitions.insert("B".into());
    assert_eq!(
        target(&catalog, &config),
        Some(("C".into(), RouteClass::Npu))
    );
    catalog.models[2].downloaded = false;
    assert_eq!(target(&catalog, &config), gpu_a);
    config.chat.routing_preference = Some(PowerSaver);
    assert_eq!(
        target(&catalog, &config),
        Some(("C".into(), RouteClass::Npu))
    );
    catalog.diagnostics.blocked_acquisitions.clear();
    assert_eq!(
        target(&catalog, &config),
        Some(("B".into(), RouteClass::Cpu))
    );
    catalog.backends[0].state = "installable".into();
    assert_eq!(
        target(&catalog, &config),
        Some(("C".into(), RouteClass::Npu))
    );
    // Downloaded Gufo still requires XDNA; a GPU alone is not enough.
    let mut no_npu = fixture(true, true, false);
    no_npu.models = vec![catalog.models[0].clone(), model(super::super::GUFO, "gufo")];
    config.chat.routing_preference = Some(Performance);
    assert_eq!(target(&no_npu, &config), gpu_a);
}

#[test]
fn ready_only_never_promotes_provisionable_choices_but_preserves_overrides() {
    let mut catalog = fixture(true, true, true);
    for m in &mut catalog.models {
        m.checkpoint = m.id.clone();
        m.downloaded = false;
    }
    let mut config = AppConfig::default();
    config.workload.auto_chat = AutoChat::ReadyOnly;
    config.models.llm_model_preferences = vec!["A".into()];
    let target = |config: &AppConfig| ChatProfiles::acquisition_target(&catalog, config);
    assert!(target(&config).is_none());
    config.chat.gpu.model = Some("A".into());
    assert_eq!(target(&config).unwrap().model, "A");
    config.chat.preferred_device = ChatDevice::Gpu;
    assert_eq!(target(&config).unwrap().class, RouteClass::Gpu);
    config.chat.gpu.model = None;
    assert_eq!(target(&config).unwrap().class, RouteClass::Gpu);

    config.chat.preferred_device = ChatDevice::Auto;
    config.chat.routing_preference = Some(PowerSaver);
    catalog.models[0].downloaded = true;
    catalog.backends[0].state = "installable".into();
    let profiles = ChatProfiles::from_catalog(&catalog, &config);
    assert!(profiles.configured_target().is_none());
    let preview = profiles.preview(&config.chat);
    assert!(preview.profile.is_none());
    assert!(preview.reason.contains("Download") && preview.reason.contains("Auto chat"));
}

#[test]
fn lineup_ranks_only_ready_routes_inside_the_winning_device() {
    let mut catalog = fixture(true, true, true);
    catalog.topology_observation = catalog
        .topology_observation
        .with_context(LemonadeOwnership::Embedded, Instant::now());
    for m in &mut catalog.models {
        m.checkpoint = m.id.clone();
    }
    let mut config = AppConfig::default();
    config.models.llm_model_preferences = vec!["A".into(), "B".into()];
    let check = |catalog: &LemonadeServerCatalog, config: &AppConfig, id: &str, class| {
        let profiles = ChatProfiles::from_catalog(catalog, config);
        let selected = profiles
            .resolve(config.chat.mode(), &config.chat)
            .profile
            .unwrap();
        assert_eq!((selected.model.as_str(), selected.class), (id, class));
        assert_eq!(profiles.configured_target(), Some(selected));
        assert_eq!(profiles.preview(&config.chat).profile, Some(selected));
    };
    let order = |ids: &[&str]| {
        crate::config::ChatLineup::try_from(ids.iter().map(|id| id.to_string()).collect::<Vec<_>>())
            .unwrap()
    };
    config.models.chat_lineup = order(&["missing", "C", "B", "A"]);
    for policy in [
        AutoChat::Recommended,
        AutoChat::PreferReady,
        AutoChat::ReadyOnly,
    ] {
        config.workload.auto_chat = policy;
        check(&catalog, &config, "B", RouteClass::Gpu);
        config.chat.routing_preference = Some(PowerSaver);
        check(&catalog, &config, "C", RouteClass::Npu);
        config.chat.routing_preference = Some(Performance);
    }
    config.workload.auto_chat = AutoChat::Recommended;
    config.chat.gpu.model = Some("A".into());
    check(&catalog, &config, "A", RouteClass::Gpu);
    config.chat.gpu.model = None;
    config.chat.preferred_device = ChatDevice::Gpu;
    check(&catalog, &config, "A", RouteClass::Gpu);
    config.chat.preferred_device = ChatDevice::Auto;
    config.models.chat_lineup = order(&["A", "B"]);
    check(&catalog, &config, "A", RouteClass::Gpu);
    config.models.chat_lineup = order(&["B"]);
    catalog.models[1].downloaded = false;
    check(&catalog, &config, "A", RouteClass::Gpu);
    catalog.models[1].downloaded = true;
    check(&catalog, &config, "B", RouteClass::Gpu);
    catalog.backends[1].state = "installable".into();
    // Ready CPU evidence for B cannot promote an installable GPU route.
    assert_eq!(
        ChatProfiles::acquisition_target(&catalog, &config)
            .unwrap()
            .model,
        "A"
    );
    config.workload.auto_chat = AutoChat::ReadyOnly;
    config.chat.routing_preference = Some(PowerSaver);
    catalog.models[2].downloaded = false;
    check(&catalog, &config, "B", RouteClass::Cpu);
}

const FLM: &str = "gemma4-it-e4b-FLM";
const OLD: &str = "registration:gemma4-it-e4b-FLM";
const LOOM: &str = "gemma-4-E4B-it-Loom";

fn gemma_catalog() -> LemonadeServerCatalog {
    let mut catalog = fixture(true, true, true);
    let mut loom = model(LOOM, "loom");
    loom.checkpoint = "loom-fun/unsloth-gemma-4-E4B-it-loom".into();
    loom.labels.insert("tool-calling".into());
    let mut flm = model(FLM, "flm");
    flm.checkpoint = "gemma4-it:e4b".into();
    flm.checkpoints
        .insert("main".into(), flm.checkpoint.clone());
    flm.source = Some("huggingface".into());
    flm.registry_source = flm.source.clone();
    for label in [
        "audio",
        "vision",
        "reasoning",
        "tool-calling",
        "chat-transcription",
    ] {
        flm.labels.insert(label.into());
    }
    catalog.models = vec![loom, flm];
    catalog
}

#[test]
fn picker_groups_checked_flm_files_then_sorts_by_any_downloaded_candidate() {
    let mut catalog = gemma_catalog();
    let chat = Capability::TextGeneration;
    let exact = catalog.logical_model(chat, OLD).unwrap().id;
    let base = catalog.logical_id_for(chat, LOOM).unwrap();
    catalog.models[0].downloaded = false;
    let mut gguf = model("Gemma-4-E4B-it-GGUF", "llamacpp");
    gguf.downloaded = false;
    gguf.checkpoint = "unsloth/gemma-4-E4B-it-GGUF:Q4_K_M".into();
    let mut cold = model("A", "llamacpp");
    cold.downloaded = false;
    catalog.models.extend([gguf, cold, model("B", "llamacpp")]);
    for enabled in [vec![exact.clone()], vec![base.clone(), exact.clone()]] {
        let rows = catalog.picker_models(chat, &enabled);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].id, base);
        assert_eq!(rows[0].candidates.len(), 3);
        assert_eq!(rows[1].display_name, "B");
        assert_eq!(rows[2].display_name, "A");
    }
    // Only the FLM artifact is downloaded. Its entire group ranks above A.
    let rows = catalog.picker_models(chat, &[]);
    assert_eq!(rows[0].id, base);
    assert_eq!(rows[2].display_name, "A");
    let a = catalog.logical_id_for(chat, "A").unwrap();
    let rows = catalog.picker_models(chat, &[a.clone(), exact]);
    assert_eq!(rows[0].id, a);
    assert_eq!(rows[1].id, base);
}

#[test]
fn portable_gemma_switches_engines_but_old_flm_choices_stay_exact() {
    let mut catalog = gemma_catalog();
    let chat = Capability::TextGeneration;
    let choices = catalog.logical_models(chat);
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].id.as_str(), "gemma-4-E4B-it");
    assert_eq!(choices[0].candidates.len(), 2);
    let shared = choices[0].id.clone();
    let old = catalog.logical_model(chat, OLD).unwrap();
    assert_eq!(old.id.as_str(), OLD);
    assert_eq!(old.candidates.len(), 1);
    assert_eq!(old.candidates[0].model.id, FLM);
    let exact = old.id;
    let mut config = AppConfig::default();
    let selector = ModelSelector::new(&catalog, &config.models, &config.embedding);
    for (id, mode, expected) in [
        (&shared, Performance, LOOM),
        (&shared, PowerSaver, FLM),
        (&exact, Performance, FLM),
        (&exact, PowerSaver, FLM),
    ] {
        config.chat.routing_preference = Some(mode);
        let profiles = ChatProfiles::for_logical(&catalog, &config, Some(id), &[], true);
        let selected = profiles.resolve(mode, &config.chat).profile.unwrap();
        assert_eq!(selected.model, expected);
        assert_eq!(
            selected.selected_model(&selector).unwrap().model_id,
            expected
        );
        assert_eq!(profiles.configured_target(), Some(selected));
    }
    config.logical_lineup = vec![exact.clone()];
    let profiles = ChatProfiles::from_catalog(&catalog, &config);
    assert_eq!(profiles.lineup.len(), 1);
    assert_eq!(profiles.lineup[0].model, FLM);
    config.chat.logical_model = Some(exact);
    config.chat.gpu.model = Some(LOOM.into());
    let conflict = ChatProfiles::from_catalog(&catalog, &config);
    assert!(
        conflict
            .resolve(Performance, &config.chat)
            .profile
            .is_none()
    );
    assert!(conflict.configured_target().is_none());
    config.chat.gpu.model = None;
    catalog.models.pop();
    assert!(catalog.logical_model(chat, OLD).is_none());
    let missing = ChatProfiles::from_catalog(&catalog, &config);
    assert!(missing.choices().is_empty());
    assert!(missing.configured_target().is_none());
}

#[test]
fn dynamic_gemma_does_not_accept_lookalikes_or_reused_registrations() {
    let chat = Capability::TextGeneration;
    let mut catalog = gemma_catalog();
    for (id, checkpoint, expected) in [
        (
            "gemma4e-flash-e4b-FLM",
            "gemma4e-flash:e4b",
            "gemma4e-flash-e4b",
        ),
        ("gemma4-it-e2b-FLM", "gemma4-it:e2b", "gemma-4-E2B-it"),
        ("gemma4-it-12b-FLM", "gemma4-it:12b", "gemma-4-12B-it"),
        (
            "user.gemma4-it-e4b-FLM",
            "other",
            "registration:user.gemma4-it-e4b-FLM",
        ),
    ] {
        let mut row = model(id, "flm");
        row.checkpoint = checkpoint.into();
        catalog.models.push(row);
        assert_eq!(catalog.logical_id_for(chat, id).unwrap().as_str(), expected);
        let exact = catalog
            .logical_model(chat, &format!("registration:{id}"))
            .unwrap();
        assert_eq!(exact.candidates.len(), 1);
        assert_eq!(exact.candidates[0].model.id, id);
    }
    let original = catalog.models[1].clone();
    let saved = catalog.logical_model(chat, OLD).unwrap().id;
    let reject = |catalog: &LemonadeServerCatalog| {
        assert_eq!(
            catalog
                .logical_model(chat, "gemma-4-E4B-it")
                .unwrap()
                .candidates
                .len(),
            1
        );
        assert!(catalog.logical_model(chat, OLD).is_none());
        let profiles =
            ChatProfiles::for_logical(catalog, &AppConfig::default(), Some(&saved), &[], false);
        assert!(profiles.choices().is_empty());
        assert!(profiles.configured_target().is_none());
    };
    let conflicts: [fn(&mut CatalogModel); 6] = [
        |m| m.checkpoint = "gemma4e-flash:e4b".into(),
        |m| {
            m.checkpoint.clear();
            m.checkpoints.clear();
        },
        |m| m.source = Some("local".into()),
        |m| m.registry_source = Some("local".into()),
        |m| m.recipe = "llamacpp".into(),
        |m| m.labels = ["embeddings".into()].into(),
    ];
    for mutate in conflicts {
        catalog.models[1] = original.clone();
        mutate(&mut catalog.models[1]);
        reject(&catalog);
    }
    assert_eq!(
        catalog.logical_id_for(Capability::Embedding, FLM).unwrap(),
        saved
    );
    catalog.models[1] = original.clone();
    catalog.models.push(original);
    reject(&catalog);
}

#[test]
fn logical_choice_narrows_serving_and_acquisition_without_authorizing_gpu() {
    let mut catalog = fixture(true, true, false);
    let mut gemma = model("Gemma-4-E4B-it-GGUF", "llamacpp");
    gemma.checkpoint = "unsloth/gemma-4-E4B-it-GGUF:Q4_K_M".into();
    catalog.models.push(gemma);
    let id = catalog
        .logical_id_for(Capability::TextGeneration, "Gemma-4-E4B-it-GGUF")
        .unwrap();
    let mut config = AppConfig::default();
    config.chat.routing_preference = Some(PowerSaver);
    let resolve = |catalog: &LemonadeServerCatalog, tools| {
        ChatProfiles::for_logical(catalog, &config, Some(&id), &[], tools)
    };
    let profiles = resolve(&catalog, false);
    let choice = profiles.resolve(PowerSaver, &config.chat).profile.unwrap();
    assert_eq!(choice.model, "Gemma-4-E4B-it-GGUF");
    assert_eq!(choice.backend(), "cpu");
    assert_eq!(profiles.configured_target(), Some(choice));
    assert!(resolve(&catalog, true).choices().is_empty());
    assert!(resolve(&catalog, true).configured_target().is_none());
    catalog
        .models
        .last_mut()
        .unwrap()
        .labels
        .insert("tool-calling".into());
    assert!(resolve(&catalog, true).configured_target().is_some());
    catalog.models.last_mut().unwrap().downloaded = false;
    let pending = resolve(&catalog, true);
    assert!(pending.choices().is_empty());
    assert_eq!(pending.configured_target().unwrap().backend(), "cpu");
    catalog.models.pop();
    let missing = resolve(&catalog, false);
    assert!(missing.resolve(Performance, &config.chat).profile.is_none());
    assert!(missing.configured_target().is_none());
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
