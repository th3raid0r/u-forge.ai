mod wire;
use super::*;
use crate::GpuRuntimePreference::{Vendor, Vulkan};
use crate::lemonade::chat_selection::{GUFO, LOOM};

const QWEN: &str = "Qwen4-35B-A3B-GGUF";
const GEMMA: &str = "Gemma-4-E4B-it-GGUF";

fn machine(amd: bool, xdna: bool, vram: Option<f64>) -> LemonadeServerCatalog {
    let gpu = if amd { "amd_gpu" } else { "nvidia_gpu" };
    let raw = json!({"devices": {
        "cpu":{"available":true},
        (gpu): [{"family": if amd { "gfx1151" } else { "ampere" }, "available":true, "integrated":amd, "vram_gb":vram}],
        "amd_npu":{"available":xdna,"family":"XDNA2"}
    }});
    let mut c = fixture(true, true, xdna);
    c.amd_devices = AmdDevices::from_system_info(&raw);
    c.topology_observation = TopologyObservation::from_system_info(&raw, &c.amd_devices)
        .with_context(LemonadeOwnership::Embedded, Instant::now());
    c.memory_gb = 64.;
    c.backends[1].devices = vec![gpu.into()];
    c.backends.push(InstalledBackend {
        backend: if amd { "rocm" } else { "cuda" }.into(),
        ..c.backends[1].clone()
    });
    let qwen = "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL";
    c.models = [
        (
            GEMMA,
            "llamacpp",
            "unsloth/gemma-4-E4B-it-GGUF:Q4_K_M",
            5.97,
        ),
        (QWEN, "llamacpp", qwen, 22.),
        (LOOM, "loom", "loom-fun/unsloth-gemma-4-E4B-it-loom", 8.),
        (GUFO, "gufo", qwen, 22.),
    ]
    .into_iter()
    .map(|(id, recipe, checkpoint, size)| CatalogModel {
        checkpoint: checkpoint.into(),
        size_gb: Some(size),
        ..model(id, recipe)
    })
    .collect();
    c
}

fn config() -> AppConfig {
    let mut config = AppConfig::default();
    config.chat.routing_preference = Some(Performance);
    config.models.load_params.clear();
    config
}

fn logical(c: &LemonadeServerCatalog, id: &str) -> LogicalModelId {
    c.logical_id_for(Capability::TextGeneration, id).unwrap()
}

fn choice(c: &LemonadeServerCatalog, cfg: &AppConfig, id: Option<&LogicalModelId>) -> ChatProfile {
    let profiles = match id {
        Some(_) => ChatProfiles::for_logical(c, cfg, id, &[], false),
        None => ChatProfiles::from_catalog(c, cfg),
    };
    let selected = profiles
        .resolve(cfg.chat.mode(), &cfg.chat)
        .profile
        .unwrap();
    assert_eq!(profiles.configured_target(), Some(selected));
    assert_eq!(profiles.preview(&cfg.chat).profile, Some(selected));
    selected.clone()
}

#[test]
fn fresh_tiers_resolve_pinned_packages_and_skip_oversized_models() {
    let gguf = include_str!("../../../catalog/logical/chat.tsv");
    let mut c = machine(false, true, Some(14.));
    c.models.clear();
    // Reverse inventory order so neither setup nor activation can just
    // take the first fitting file. Check logical IDs against catalog evidence.
    let saver = [
        "qwen3.5:0.8b",
        "qwen3.5:2b",
        "qwen3.5:4b",
        "qwen3.5:9b",
        "gemma4-it:12b",
        "qwen4:35b-a3b",
    ];
    let performance = [
        "Qwen4-35B-A3B",
        "Gemma-4-26B-A4B-it",
        "Gemma-4-12B-it",
        "Gemma-4-E4B-it",
        "Qwen3.5-4B",
        "Qwen3.5-0.8B",
    ];
    for mode in [Performance, PowerSaver] {
        let mut cfg = config();
        cfg.chat.routing_preference = Some(mode);
        let picker = cfg.chat_picker();
        assert_eq!(picker.lineup.len(), 6);
        c.models.clear();
        for i in (0..6).rev() {
            let (wire, recipe, checkpoint) = if mode == PowerSaver {
                (
                    format!("{}-FLM", saver[i].replace(':', "-")),
                    "flm",
                    saver[i],
                )
            } else {
                let wire = format!("{}-GGUF", performance[i]);
                let checkpoint = gguf
                    .lines()
                    .find_map(|line| line.strip_prefix(&format!("llamacpp\t{wire}\t")))
                    .unwrap();
                (wire, "llamacpp", checkpoint)
            };
            c.models.push(CatalogModel {
                checkpoint: checkpoint.into(),
                size_gb: Some(
                    [24., 16., 8., 5., 2., 1.][if mode == PowerSaver { 5 - i } else { i }],
                ),
                ..model(&wire, recipe)
            });
            assert_eq!(logical(&c, &wire), picker.lineup[i]);
        }
        c.memory_gb = 14.;
        let ready = choice(&c, &cfg, None);
        let preferred = &picker.lineup[if mode == PowerSaver { 0 } else { 2 }];
        assert_eq!(&ready.logical, preferred);
        assert_eq!(
            ready.backend(),
            if mode == PowerSaver { "npu" } else { "cuda" }
        );
        for m in &mut c.models {
            m.downloaded = false;
        }
        let cold = ChatProfiles::from_catalog(&c, &cfg);
        assert!(cold.choices().is_empty());
        assert_eq!(&cold.configured_target().unwrap().logical, preferred);
        if mode == PowerSaver {
            // A cached GPU-only row isn't a runnable choice in Saver.
            c.models.push(CatalogModel {
                checkpoint: "loom-fun/unsloth-gemma-4-E4B-it-loom".into(),
                size_gb: Some(5.),
                ..model(LOOM, "loom")
            });
            let raw = json!({"devices": {
                "amd_gpu": [{"family":"gfx1151", "available":true, "integrated":true}],
                "amd_npu": {"family":"XDNA2","available":true}
            }});
            c.amd_devices = AmdDevices::from_system_info(&raw);
            c.topology_observation = TopologyObservation::from_system_info(&raw, &c.amd_devices)
                .with_context(LemonadeOwnership::Embedded, Instant::now());
            let deferred = ChatProfiles::from_catalog(&c, &cfg);
            assert!(deferred.choices().iter().any(|p| p.model == LOOM));
            assert!(deferred.resolve(mode, &cfg.chat).profile.is_none());
            assert_eq!(&deferred.configured_target().unwrap().logical, preferred);
        }
    }
}

#[test]
fn saver_qwen4_requires_the_discovered_npu_package_and_room_to_run() {
    let mut cfg = config();
    cfg.chat.routing_preference = Some(PowerSaver);
    let mut c = machine(false, true, Some(48.));
    let wire = "qwen4-35b-a3b-FLM";
    // Lemonade builds these registrations dynamically from flm list --json.
    let package = |id, checkpoint: &str| CatalogModel {
        checkpoint: checkpoint.into(),
        size_gb: Some(25.),
        labels: ["chat", "vision", "reasoning", "tool-calling"]
            .map(String::from)
            .into(),
        ..model(id, "flm")
    };
    let preview = "qwen4-oga-hipep-35b-a3b-FLM";
    c.models = vec![
        package(preview, "qwen4-oga-hipep:35b-a3b"),
        package(wire, "qwen4:35b-a3b"),
    ];
    c.models[0].size_gb = None; // The preview has no manifest footprint.
    let id = logical(&c, wire);
    assert_eq!(id.as_str(), "Qwen4-35B-A3B");
    assert_ne!(logical(&c, preview), id);
    assert_eq!(cfg.chat_picker().backends[&id], ChatBackend::Flm);
    c.memory_gb = 48.; // 64 GB is a recommendation, not a hard minimum.
    let selected = choice(&c, &cfg, None);
    assert_eq!((selected.model.as_str(), selected.backend()), (wire, "npu"));

    let unavailable = |c: &LemonadeServerCatalog| {
        let profiles = ChatProfiles::from_catalog(c, &cfg);
        assert!(profiles.resolve(PowerSaver, &cfg.chat).profile.is_none());
    };
    c.models[1].downloaded = false;
    // An explicit choice must not substitute the preview. Unpinned Auto
    // can fall back outside an entirely unavailable lineup.
    let pinned = ChatProfiles::for_logical(&c, &cfg, Some(&id), &[], false);
    assert!(pinned.resolve(PowerSaver, &cfg.chat).profile.is_none());
    c.models[0].downloaded = false;
    unavailable(&c);
    c.models[1].downloaded = true;
    c.memory_gb = 16.;
    unavailable(&c);
    c.models.push(CatalogModel {
        checkpoint: "qwen3.5:4b".into(),
        size_gb: Some(4.),
        ..model("qwen3.5-4b-FLM", "flm")
    });
    assert_eq!(choice(&c, &cfg, None).model, "qwen3.5-4b-FLM");
    c.memory_gb = 64.;
    c.backends.retain(|b| b.recipe != "flm");
    unavailable(&c);
    c.models.push(CatalogModel {
        checkpoint: "unsloth/gemma-4-E4B-it-GGUF:Q4_K_M".into(),
        size_gb: Some(5.97),
        ..model(GEMMA, "llamacpp")
    });
    assert_eq!(choice(&c, &cfg, None).backend(), "cpu");
}

#[test]
fn saved_saver_qwen36_round_trips_and_resolves_the_old_registration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    let app = AppConfig::load(&path).unwrap();
    let mut c = machine(false, true, Some(48.));
    let old = "qwen3.6-moe-35b-a3b-FLM";
    c.models.push(CatalogModel {
        checkpoint: "qwen3.6-moe:35b-a3b".into(),
        size_gb: Some(20.6),
        ..model(old, "flm")
    });
    let id = logical(&c, old);
    assert_eq!(id.as_str(), "Qwen3.6-35B-A3B");
    let mut pair = app.backend_profiles();
    pair.active = PowerSaver;
    let picker = pair.picker_mut(PowerSaver);
    let current = picker.lineup.pop().unwrap();
    picker.backends.remove(&current);
    picker.lineup.push(id.clone());
    picker.backends.insert(id.clone(), ChatBackend::Flm);
    picker.chat = Some(id);
    app.persist_backend_profiles(&pair).unwrap();
    let reopened = AppConfig::load(&path).unwrap();
    assert_eq!(reopened.chat_picker(), pair.picker(PowerSaver));
    assert_eq!(choice(&c, &reopened, None).model, old);
}

#[test]
fn capacity_context_lineup_and_identity_apply_before_ranking() {
    let mut cfg = config();
    let mut c = machine(false, false, Some(12.));
    let qwen = logical(&c, QWEN);
    let gemma = logical(&c, GEMMA);
    let check =
        |c: &LemonadeServerCatalog, cfg: &AppConfig, id: Option<&LogicalModelId>, name, backend| {
            let p = choice(c, cfg, id);
            assert_eq!(p.model, name);
            assert_eq!(p.backend(), backend);
            assert_eq!(p.fit, Fit::Estimated);
        };
    check(&c, &cfg, None, GEMMA, "cuda");
    check(&c, &cfg, Some(&qwen), QWEN, "cpu");
    cfg.models.default_gpu_runtime = Vulkan;
    check(&c, &cfg, None, GEMMA, "vulkan");
    cfg.models.default_gpu_runtime = Vendor;
    c.memory_gb = 16.;
    let denied = ChatProfiles::for_logical(&c, &cfg, Some(&qwen), &[], false);
    assert!(denied.configured_target().is_none());
    assert!(
        denied
            .resolve(Performance, &cfg.chat)
            .reason
            .contains("memory")
    );
    c = machine(false, false, Some(32.));
    check(&c, &cfg, None, QWEN, "cuda");
    let ordered = ChatProfiles::for_logical(&c, &cfg, None, &[gemma, qwen], false);
    assert_eq!(ordered.configured_target().unwrap().model, GEMMA);
    cfg.models
        .load_params
        .entry(QWEN.into())
        .or_default()
        .ctx_size = Some(65536);
    check(&c, &cfg, None, GEMMA, "cuda");
    c.models[1].max_context_window = Some(4096);
    check(&c, &cfg, None, QWEN, "cuda");
    c.models[1].min_resident_gb = Some(40.);
    check(&c, &cfg, None, GEMMA, "cuda");
    let c = machine(false, false, None);
    assert_eq!(choice(&c, &cfg, None).fit, Fit::Unknown);
    let c = machine(true, true, Some(1.));
    check(&c, &config(), None, GUFO, "rocm");
}

#[test]
fn saved_registration_is_exact_even_after_a_custom_row_joins_a_group() {
    let mut c = machine(true, true, Some(1.));
    let chat = Capability::TextGeneration;
    let wire = "user.my-model:Q4";
    let mut custom = model(wire, "llamacpp");
    custom.checkpoint = "unrecognized".into();
    c.models.push(custom);
    let saved = logical(&c, wire);
    assert_eq!(saved.as_str(), "registration:user.my-model:Q4");

    // Simulate a catalog upgrade recognizing this exact artifact.
    let checkpoint = c.models[1].checkpoint.clone();
    c.models.last_mut().unwrap().checkpoint = checkpoint;
    assert_eq!(logical(&c, wire), logical(&c, GUFO));
    assert!(!c.logical_models(chat).iter().any(|m| m.id == saved));
    let exact = c.logical_model(chat, saved.as_str()).unwrap();
    assert_eq!(exact.id, saved);
    assert_eq!(exact.candidates.len(), 1);
    assert_eq!(exact.candidates[0].model.id, wire);
    let mut cfg = config();
    cfg.logical_lineup = vec![saved.clone()];
    let profiles = ChatProfiles::from_catalog(&c, &cfg);
    assert_eq!(
        profiles
            .resolve(Performance, &cfg.chat)
            .profile
            .unwrap()
            .model,
        wire
    );
    assert!(profiles.lineup.iter().all(|p| p.model == wire));
    let mut pair = cfg.backend_profiles();
    pair.picker_mut(Performance)
        .backends
        .insert(saved.clone(), ChatBackend::Cpu);
    let scoped = pair.project(&cfg);
    let rows = c.picker_models(chat, &scoped.chat_picker().lineup);
    assert_eq!(rows[0].id, logical(&c, GUFO));
    assert!(rows[0].represents(&saved));
    assert!(rows[0].candidates.iter().any(|file| file.model.id == wire));
    assert!(rows[0].candidates.iter().any(|file| file.model.id == GUFO));
    assert_eq!(
        rows.iter()
            .flat_map(|row| &row.candidates)
            .filter(|file| file.model.id == wire)
            .count(),
        1
    );
    let cpu = choice(&c, &scoped, None);
    assert_eq!((cpu.model.as_str(), cpu.backend()), (wire, "cpu"));
    cfg.chat.logical_model = Some(saved.clone());
    let selected = choice(&c, &cfg, None);
    assert!(selected.matches_choice(&saved));
    assert_eq!(selected.model, wire);
    c.models.last_mut().unwrap().id = wire.to_lowercase();
    assert!(c.logical_model(chat, saved.as_str()).is_none());
    let missing = ChatProfiles::from_catalog(&c, &cfg);
    assert!(missing.choices().is_empty());
    assert!(missing.configured_target().is_none());
}

#[test]
fn explicit_qwen_keeps_engine_preference_when_context_fit_is_unknown() {
    let mut c = machine(true, true, Some(1.));
    let loom = "Qwen4-35B-A3B-Loom";
    c.models.push(CatalogModel {
        checkpoint: "loom-fun/Qwen-Qwen4-35B-A3B-loom".into(),
        size_gb: Some(22.),
        ..model(loom, "loom")
    });
    let mut cfg = config();
    cfg.models.default_gpu_runtime = Vendor;
    let qwen = logical(&c, GUFO);
    assert_eq!(choice(&c, &cfg, Some(&qwen)).model, GUFO);
    cfg.models
        .load_params
        .entry(GUFO.into())
        .or_default()
        .ctx_size = Some(1_048_576);
    let auto = choice(&c, &cfg, None);
    assert_eq!(auto.model, loom);
    assert_eq!(auto.fit, Fit::Estimated);

    cfg.chat.logical_model = Some(qwen);
    let preferred = choice(&c, &cfg, None);
    assert_eq!(preferred.model, GUFO);
    assert_eq!(preferred.fit, Fit::Unknown);
    let selector = ModelSelector::new(&c, &cfg.models, &cfg.embedding);
    assert_eq!(
        preferred
            .selected_model(&selector)
            .unwrap()
            .load_opts
            .ctx_size,
        Some(1_048_576)
    );

    cfg.models.default_gpu_runtime = Vulkan;
    cfg.models
        .load_params
        .entry(QWEN.into())
        .or_default()
        .ctx_size = Some(1_048_576);
    let vulkan = choice(&c, &cfg, None);
    assert_eq!(vulkan.backend(), "vulkan");
    assert_eq!(vulkan.model, QWEN);
    cfg.models.default_gpu_runtime = Vendor;
    c.models
        .iter_mut()
        .find(|m| m.id == GUFO)
        .unwrap()
        .min_resident_gb = Some(80.);
    assert_eq!(choice(&c, &cfg, None).model, loom);
}

#[test]
fn shared_gpu_capacity_is_bounded_by_both_host_and_aperture() {
    let mut c = machine(true, true, Some(0.5));
    let cfg = config();
    let qwen = logical(&c, QWEN);
    let observe = |c: &mut LemonadeServerCatalog, integrated, shared: f64, host| {
        let raw = json!({"devices":{
            "cpu":{"available":true},
            "amd_npu":{"available":true,"family":"XDNA2"},
            "amd_gpu":[{"available":true,"family":"gfx1151","integrated":integrated,
                        "vram_gb":0.5,"virtual_mem_gb":shared}]
        }});
        c.memory_gb = host;
        c.amd_devices = AmdDevices::from_system_info(&raw);
        c.topology_observation = TopologyObservation::from_system_info(&raw, &c.amd_devices)
            .with_context(LemonadeOwnership::Embedded, Instant::now());
    };
    observe(&mut c, true, 12., 64.);
    assert_eq!(choice(&c, &cfg, Some(&qwen)).backend(), "cpu");
    observe(&mut c, false, 124., 64.);
    assert_eq!(choice(&c, &cfg, Some(&qwen)).backend(), "cpu");
    observe(&mut c, true, 124., 16.);
    let denied = ChatProfiles::for_logical(&c, &cfg, Some(&qwen), &[], false);
    assert!(denied.configured_target().is_none());
    observe(&mut c, true, 124., 0.);
    assert_eq!(choice(&c, &cfg, Some(&qwen)).fit, Fit::Unknown);
    observe(&mut c, true, 124., 64.);
    assert_eq!(choice(&c, &cfg, Some(&qwen)).model, GUFO);
    let mut saver = cfg;
    saver.chat.routing_preference = Some(PowerSaver);
    assert_eq!(choice(&c, &saver, Some(&qwen)).backend(), "cpu");
}

#[test]
fn automatic_context_is_not_an_explicit_request_for_the_ceiling() {
    let mut c = machine(false, false, Some(32.));
    c.memory_gb = 64.;
    let mut cfg = config();
    let qwen = logical(&c, QWEN);
    c.models[1].max_context_window = Some(65536);
    c.models[1].context_length = Some(65536);
    let fit = |c: &LemonadeServerCatalog, cfg: &AppConfig| {
        let profile = choice(c, cfg, Some(&qwen));
        assert_eq!(profile.backend(), "cuda");
        profile.fit
    };
    assert_eq!(fit(&c, &cfg), Fit::Estimated);
    c.models[1].context_length = Some(49152);
    assert_eq!(fit(&c, &cfg), Fit::Unknown);
    c.models[1].context_length = Some(65536);
    c.models[1].recipe_options = json!({"ctx_size":65536});
    assert_eq!(fit(&c, &cfg), Fit::Unknown);

    let set_context = |cfg: &mut AppConfig, tokens| {
        cfg.models
            .load_params
            .entry(QWEN.into())
            .or_default()
            .ctx_size = Some(tokens);
    };
    set_context(&mut cfg, 4096);
    assert_eq!(fit(&c, &cfg), Fit::Estimated);
    c.models[1].recipe_options = json!({});
    set_context(&mut cfg, 65536);
    assert_eq!(fit(&c, &cfg), Fit::Unknown);
    assert_eq!(choice(&c, &cfg, None).model, GEMMA);
    c.models[1].min_resident_gb = Some(40.);
    assert_eq!(choice(&c, &cfg, Some(&qwen)).backend(), "cpu");
}

#[test]
fn legacy_pin_and_changed_load_do_not_substitute_or_rebind() {
    let mut cfg = config();
    let mut c = machine(false, false, Some(12.));
    cfg.chat.gpu.model = Some(QWEN.into());
    let selected = choice(&c, &cfg, None);
    assert_eq!(selected.model, QWEN);
    assert_eq!(selected.backend(), "cpu");
    cfg.models
        .load_params
        .entry(QWEN.into())
        .or_default()
        .ctx_size = Some(4096);
    assert!(
        selected
            .selected_model(&ModelSelector::new(&c, &cfg.models, &cfg.embedding))
            .is_none()
    );
    c.memory_gb = 16.;
    let profiles = ChatProfiles::from_catalog(&c, &cfg);
    assert!(profiles.resolve(Performance, &cfg.chat).profile.is_none());
    assert!(profiles.configured_target().is_none());
    assert!(
        profiles
            .insufficient_capacity()
            .contains(&(QWEN.into(), RouteClass::Cpu))
    );
}

#[test]
fn projected_chat_cannot_replace_missing_or_conflicting_exact_choices() {
    let mut c = machine(false, false, Some(32.));
    let mut pair = config().backend_profiles();
    pair.logical.chat = Some(logical(&c, GEMMA));
    let denied = |c: &LemonadeServerCatalog, cfg: AppConfig| {
        let profiles = ChatProfiles::from_catalog(c, &cfg);
        assert!(profiles.resolve(Performance, &cfg.chat).profile.is_none());
        assert!(profiles.preview(&cfg.chat).profile.is_none());
        assert!(ChatProfiles::acquisition_target(c, &cfg).is_none());
    };
    pair.performance.chat.gpu.model = Some(QWEN.into());
    denied(&c, pair.project(&config()));
    pair.performance.chat.preferred_device = ChatDevice::Gpu;
    denied(&c, pair.project(&config()));
    pair.performance.chat.gpu.model = None;
    c.models.retain(|m| m.id != GEMMA && m.id != LOOM);
    denied(&c, pair.project(&config()));
}

#[test]
fn unsupported_loom_does_not_disqualify_a_smaller_artifact() {
    let mut c = machine(true, false, Some(12.));
    let raw = json!({"devices":{
        "cpu":{"available":true},
        "amd_gpu":[{"available":true,"integrated":false,"family":"gfx1201","vram_gb":12.}]
    }});
    c.amd_devices = AmdDevices::from_system_info(&raw);
    c.topology_observation = TopologyObservation::from_system_info(&raw, &c.amd_devices)
        .with_context(LemonadeOwnership::Embedded, Instant::now());
    let p = choice(&c, &config(), None);
    assert_eq!(p.model, GEMMA);
    assert_eq!(p.backend(), "rocm");
}

#[test]
fn vendor_mismatch_and_stale_snapshots_never_rebind_the_old_choice() {
    let cfg = config();
    let mut c = machine(false, false, Some(12.));
    let chosen = choice(&c, &cfg, None);
    c.backends.last_mut().unwrap().devices = vec!["amd_gpu".into()];
    assert_eq!(choice(&c, &cfg, None).backend(), "vulkan");
    assert!(
        chosen
            .selected_model(&ModelSelector::new(&c, &cfg.models, &cfg.embedding))
            .is_none()
    );
    c.topology_observation = c.topology_observation.with_context(
        LemonadeOwnership::Embedded,
        Instant::now() - Duration::from_secs(86400),
    );
    let stale = ChatProfiles::from_catalog(&c, &cfg);
    assert!(stale.choices().is_empty());
    assert!(stale.configured_target().is_none());
    assert!(
        stale
            .resolve(Performance, &cfg.chat)
            .reason
            .contains("Refresh")
    );
}
