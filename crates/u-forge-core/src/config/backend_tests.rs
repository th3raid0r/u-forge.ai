use super::*;
use crate::routing_policy::ManualRoutingPreference::{Performance, PowerSaver};
use std::fs;

const SAVER: &str = include_str!("fixtures/legacy-saver.toml");

fn load(source: &str) -> (tempfile::TempDir, PathBuf, AppConfig) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    fs::write(&path, source).unwrap();
    let app = AppConfig::load(&path).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), source);
    (dir, path, app)
}

#[test]
fn desktop_generation_and_regeneration_are_ready_before_discovery() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let paths = UserPaths::from_bases(
        temp.path().join("config"),
        temp.path().join("data"),
        temp.path().join("cache"),
    );
    let defaults = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../defaults");
    paths.initialize(&defaults)?;
    let path = &paths.config_file;
    let original = fs::read_to_string(path)?;
    let initial: toml::Value = toml::from_str(&original)?;
    assert_eq!(initial["backend"]["active"].as_str(), Some("performance"));
    fs::remove_file(path)?;
    paths.initialize(&defaults)?;
    assert_eq!(fs::read_to_string(path)?, original);
    let app = AppConfig::load_desktop_profile(path)?;
    assert_eq!(fs::read_to_string(path)?, original);
    assert_eq!(initial["config_version"].as_integer(), Some(1));
    app.persist_backend_profiles(&app.backend_profiles())?;
    assert_eq!(fs::read_to_string(path)?, original);
    assert_eq!(app.storage.db_path, paths.db_dir);
    assert_eq!(
        app.data.schema_dir,
        DataConfig::schema_in(&paths.defaults_dir)
    );
    let mut catalog = crate::lemonade::LemonadeServerCatalog::default();
    catalog.diagnostics.system_info = Some("offline".into());
    let mut discovered = app.clone();
    assert!(!discovered.initialize_hardware_profile(&catalog));
    catalog.diagnostics.system_info = None;
    assert!(discovered.initialize_hardware_profile(&catalog));
    assert_eq!(
        discovered.models.default_gpu_runtime,
        GpuRuntimePreference::Vulkan
    );
    app.persist_settings(&discovered)?;
    let saved = discovered.persist_backend_profiles(&discovered.backend_profiles())?;
    let text = fs::read_to_string(path)?;
    for contents in [&original, &text] {
        for retired in [
            "_weight",
            "max_history_turns",
            "max_context_tokens",
            "Flat profiles",
            "placeholder",
        ] {
            assert!(!contents.contains(retired), "{retired}");
        }
    }
    let mut restarted = AppConfig::load_desktop_profile(path)?;
    assert!(!restarted.initialize_hardware_profile(&catalog));
    assert_eq!(restarted.backend_profiles(), saved.backend_profiles());
    assert_eq!(fs::read_to_string(path)?, text);
    Ok(())
}

#[test]
fn previous_bge_factory_pair_keeps_first_discovery_pending() -> Result<()> {
    let (_dir, path, app) = load(include_str!("../../../../defaults/config/u-forge.toml"));
    let mut pair = app.backend_profiles();
    // Before #678 the template set Performance batches, while desktop
    // generation materialized only the Rust context default for Power Saver.
    let models = &mut pair.performance.models;
    let bge = models.load_params.get_mut(factory::RERANKER).unwrap();
    bge.batch_size = Some(2048);
    bge.ubatch_size = Some(2048);
    let mut custom = app.persist_backend_profiles(&pair)?;
    assert!(!custom.initialize_hardware_profile(&Default::default()));

    let models = &mut pair.power_saver.models;
    let bge = models.load_params.get_mut(factory::RERANKER).unwrap();
    bge.batch_size = None;
    bge.ubatch_size = None;
    custom.persist_backend_profiles(&pair)?;
    let saved = fs::read_to_string(&path)?;
    let mut pending = AppConfig::load_desktop_profile(&path)?;
    assert_eq!(fs::read_to_string(&path)?, saved);
    assert!(!pending.custom_hardware_profile);
    assert!(pending.initialize_hardware_profile(&Default::default()));
    assert_eq!(
        pending.models.load_params,
        pair.performance.models.load_params
    );
    assert_eq!(pending.backend_profiles().power_saver, pair.power_saver);

    pair.power_saver.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled;
    let mut edited = AppConfig::load_desktop_profile(&path)?.persist_backend_profiles(&pair)?;
    assert!(!edited.initialize_hardware_profile(&Default::default()));
    assert_eq!(edited.backend_profiles(), pair);
    Ok(())
}

#[test]
fn previous_flat_factory_keeps_discovery_pending_across_migration_and_restart() -> Result<()> {
    // Packaged defaults/config/u-forge.toml from 1476faf6, not today's defaults.
    let flat = include_str!("fixtures/flat-factory.toml");
    let (_dir, path, original) = load(flat);
    let migrated = AppConfig::load_desktop_profile(&path)?;
    assert!(!migrated.lemonade.hardware_profile_initialized);
    assert!(!migrated.custom_hardware_profile);
    let saved = fs::read_to_string(&path)?;
    let mut reopened = AppConfig::load_desktop_profile(&path)?;
    assert_eq!(fs::read_to_string(&path)?, saved);
    assert!(reopened.initialize_hardware_profile(&Default::default()));
    assert_eq!(reopened.models.load_params, original.models.load_params);
    assert_eq!(
        reopened.models.default_gpu_runtime,
        GpuRuntimePreference::Vulkan
    );

    let edited = flat.replace("preferred_device = \"auto\"", "preferred_device = \"cpu\"");
    let (_dir, path, original) = load(&edited);
    let mut custom = AppConfig::load_desktop_profile(&path)?;
    assert!(!custom.initialize_hardware_profile(&Default::default()));
    assert_eq!(custom.chat.preferred_device, ChatDevice::Cpu);
    assert_eq!(custom.models, original.models);
    assert_eq!(
        custom.backend_profiles().power_saver,
        original.backend_profiles().power_saver
    );
    Ok(())
}

#[test]
fn interrupted_flat_install_keeps_first_discovery_pending() -> Result<()> {
    let mut flat =
        AppConfig::parse_profile(include_str!("../../../../defaults/config/u-forge.toml"))?;
    flat.chat.routing_preference = None;
    let mut legacy = toml::Table::try_from(&flat)?;
    let embedding = legacy["embedding"].as_table_mut().unwrap();
    embedding.insert("gpu_weight".into(), 40.into());
    embedding.insert("cpu_weight".into(), 10.into());
    embedding.insert("npu_weight".into(), 100.into());
    let (_dir, path, _) = load(&toml::to_string(&legacy)?);
    let mut migrated = AppConfig::load_desktop_profile(&path)?;
    assert!(!fs::read_to_string(&path)?.contains("_weight"));
    assert!(migrated.initialize_hardware_profile(&Default::default()));
    assert_eq!(
        migrated.models.default_gpu_runtime,
        GpuRuntimePreference::Vulkan
    );
    Ok(())
}

#[test]
fn assistant_mode_upgrades_on_save_and_round_trips() -> Result<()> {
    assert_eq!(
        AppConfig::default().chat.assistant_mode,
        AssistantMode::Hybrid
    );
    for (required, expected) in [(false, AssistantMode::Hybrid), (true, AssistantMode::Code)] {
        let (_dir, path, original) = load(&format!("[chat]\nforce_code_mode = {required}\n"));
        assert_eq!(original.chat.assistant_mode, expected);
        let mut saved = AppConfig::load_desktop_profile(&path)?;
        for mode in [
            expected,
            AssistantMode::Chat,
            AssistantMode::Tool,
            AssistantMode::Hybrid,
            AssistantMode::Code,
        ] {
            let mut draft = saved.clone();
            draft.chat.assistant_mode = mode;
            saved.persist_settings(&draft)?;
            let text = fs::read_to_string(&path)?;
            assert!(!text.contains("force_code_mode"));
            assert!(text.contains("assistant_mode"));
            saved = AppConfig::load_desktop_profile(&path)?;
            assert_eq!(saved.chat.assistant_mode, mode);
        }
    }
    Ok(())
}

#[test]
fn desktop_migrates_flat_and_paired_choices_once() -> Result<()> {
    let old = format!(
        "{SAVER}
[lemonade]
hardware_profile_initialized = false
[data]
schema_dir = '/my rules'
import_file = '/my world'
[chat.agent]
schema_summary_tokens = 123
repeated_call_limit = 5
"
    );
    let (_dir, path, app) = load(&old);
    let mut expected = app.backend_profiles();
    let flat = AppConfig::load_desktop_profile(&path)?;
    assert_eq!(flat.backend_profiles(), expected);
    assert_eq!(flat.manual_routing_preference, Some(Performance));
    assert_eq!(flat.chat.agent.repeated_call_limit, 5);
    assert_eq!(flat.data.schema_dir, Path::new("/my rules"));
    assert_eq!(flat.data.import_file, Path::new("/my world"));
    let upgraded = fs::read_to_string(&path)?;
    assert!(upgraded.contains("# shared"));
    assert!(!upgraded.contains("schema_summary_tokens"));
    assert!(!upgraded.contains("embedding_dimensions"));
    assert!(!upgraded.contains("max_context_tokens"));
    assert_eq!(
        AppConfig::load_desktop_profile(&path)?.backend_profiles(),
        expected
    );
    assert_eq!(fs::read_to_string(&path)?, upgraded);

    expected.performance.chat.preferred_device = ChatDevice::Cpu;
    expected.performance.chat.cpu.model = Some("local-cpu".into());
    expected.performance.chat.response_reserve = 617;
    expected.performance.embedding.cpu_enabled = false;
    expected.power_saver.embedding.gpu_weight = 87;
    expected.power_saver.chat.gpu.max_tokens = Some(321);
    expected.picker_mut(Performance).lineup.reverse();
    let mut pair = toml::Table::try_from(&expected)?;
    for mode in ["performance", "power_saver"] {
        let chat = pair[mode]["chat"].as_table_mut().unwrap();
        chat.insert("max_history_turns".into(), 17.into());
        chat.insert("max_context_tokens".into(), 8192.into());
    }
    let mut document: toml::Table = toml::from_str(&upgraded)?;
    document.remove("config_version").unwrap();
    document["lemonade"]["hardware_profile_initialized"] = false.into();
    // Older pairs also accepted whole-device flags and a backend order.
    // Inactive compatibility fields must not override explicit lane settings.
    let inactive = &mut pair["performance"];
    inactive["embedding"]
        .as_table_mut()
        .unwrap()
        .insert("gpu_enabled".into(), false.into());
    inactive["embedding"]
        .as_table_mut()
        .unwrap()
        .insert("npu_enabled".into(), false.into());
    inactive["models"]
        .as_table_mut()
        .unwrap()
        .insert("llamacpp_backend_preference".into(), vec!["vulkan"].into());
    document["backend"] = pair.into();
    fs::write(&path, toml::to_string(&document)?)?;
    let mut saved = AppConfig::load_desktop_profile(&path)?;
    assert!(!saved.initialize_hardware_profile(&Default::default()));
    assert_eq!(saved.backend_profiles(), expected);
    let migrated = fs::read_to_string(&path)?;
    assert!(!migrated.contains("max_history_turns"));
    assert!(!migrated.contains("max_context_tokens"));
    let reopened = AppConfig::load_desktop_profile(&path)?;
    assert_eq!(reopened.backend_profiles(), expected);
    assert_eq!(fs::read_to_string(&path)?, migrated);
    reopened.persist_backend_profiles(&expected)?;
    assert_eq!(fs::read_to_string(&path)?, migrated);
    Ok(())
}

#[test]
fn failed_desktop_migration_keeps_original_bytes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("u-forge.toml");
    for source in [
        "[chat.gpu]\nmodel = 2",
        // Valid TOML that fails the backend round-trip comparison.
        "[chat.gpu]\ntemperature = nan",
        "[backend]\nactive = 'power_saver'",
        "config_version = 999\n[backend]",
        "[chat]\npreferred_device = 'gpu'\n[backend]",
    ] {
        fs::write(&path, source)?;
        assert!(AppConfig::load_desktop_profile(&path).is_err());
        assert_eq!(fs::read_to_string(&path)?, source);
    }
    Ok(())
}

#[test]
fn packaged_models_keep_factory_preferences_and_shared_contexts() {
    let (_, _, app) = load(include_str!("../../../../defaults/config/u-forge.toml"));
    let pair = app.backend_profiles();
    let defaults = ModelConfig::default();

    // The Performance template supplies batch settings and an extra Nomic entry,
    // not the custom/legacy Gemma registrations. Compare explicit contexts
    // rather than ctx_size_for, whose fallback could mask a missing key.
    for id in [
        factory::GEMMA_FLM,
        factory::GEMMA_GGUF,
        factory::RERANKER,
        QwenProfile::DEFAULT.model,
        QwenProfile::LEGACY.model,
    ] {
        let context = defaults.load_params[id].ctx_size.unwrap();
        assert_eq!(app.models.load_params[id].ctx_size, Some(context), "{id}");
    }

    for mode in [Performance, PowerSaver] {
        let models = &pair.get(mode).models;
        assert_eq!(
            models.embedding_model_preferences,
            defaults.embedding_model_preferences
        );
        assert_eq!(
            models.high_quality_embedding_models,
            defaults.high_quality_embedding_models
        );
        assert_eq!(
            models.reranker_model_preferences,
            defaults.reranker_model_preferences
        );
        assert_eq!(models.stt_model_preferences, defaults.stt_model_preferences);
        assert_eq!(models.llm_model_preferences, defaults.llm_model_preferences);
        assert_eq!(models.tts_model_preferences, defaults.tts_model_preferences);
        let picker = pair.picker(mode);
        assert_eq!(picker, ChatPicker::factory(mode));
        assert_eq!(picker.lineup.len(), 6);
        if mode == PowerSaver {
            assert_eq!(picker.backends.len(), 6);
            for id in &picker.lineup {
                assert_eq!(picker.backends[id], ChatBackend::Flm);
            }
        } else {
            assert!(picker.backends.is_empty());
        }
    }
}

#[test]
fn bge_load_params_match_context_unless_explicitly_configured() -> Result<()> {
    let (_dir, path, app) = load(include_str!("../../../../defaults/config/u-forge.toml"));
    let mut pair = app.backend_profiles();
    for mode in [Performance, PowerSaver] {
        let opts = pair.get(mode).models.load_options_for(factory::RERANKER);
        assert_eq!(opts.ctx_size, Some(8192));
        assert_eq!(opts.batch_size, opts.ctx_size);
        assert_eq!(opts.ubatch_size, opts.ctx_size);
    }

    let models = &mut pair.performance.models;
    models.reranker_model_preferences = vec!["custom-ranker".into()];
    let bge = models.load_params.get_mut(factory::RERANKER).unwrap();
    bge.batch_size = Some(2048);
    bge.ubatch_size = Some(2048);
    app.persist_backend_profiles(&pair)?;
    let saved = fs::read_to_string(&path)?;
    let reopened = AppConfig::load_desktop_profile(&path)?;
    assert_eq!(reopened.models, pair.performance.models);
    assert_eq!(fs::read_to_string(path)?, saved);
    Ok(())
}

#[test]
fn only_new_profiles_get_automatic_retrieval_placement() {
    use LlamaCppDevice::{Auto, Cpu, Disabled, Gpu};
    let factory = include_str!("../../../../defaults/config/u-forge.toml");
    for (source, standard, rerank) in [
        (factory.to_string(), Auto, Auto),
        (
            factory
                .replacen("llamacpp_device = \"auto\"", "llamacpp_device = \"cpu\"", 2)
                .replacen("npu_enabled = true", "npu_enabled = false", 1),
            Cpu,
            Cpu,
        ),
        (
            "[embedding.standard]\nllamacpp_device='gpu'\n[reranking]\nllamacpp_device='disabled'"
                .into(),
            Gpu,
            Disabled,
        ),
    ] {
        let (_dir, path, mut app) = load(&source);
        app.initialize_hardware_profile(&Default::default());
        let mut pair = app.backend_profiles();
        assert_eq!(
            pair.performance.embedding.standard.llamacpp_device,
            standard
        );
        assert_eq!(pair.performance.reranking.llamacpp_device, rerank);
        assert_eq!(pair.power_saver.embedding.standard.llamacpp_device, Auto);
        assert_eq!(pair.power_saver.reranking.llamacpp_device, Auto);
        for mode in [PowerSaver, Performance] {
            pair.active = mode;
            AppConfig::load(&path)
                .unwrap()
                .persist_backend_profiles(&pair)
                .unwrap();
            assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), pair);
        }
    }
}

#[test]
fn shared_models_round_trip_offline_without_becoming_device_pins() {
    let (_dir, path, app) = load("");
    let mut draft = app.backend_profiles();
    draft.logical = toml::from_str(
        r#"
        chat = "Qwen4-35B-A3B"
        standard = "embeddinggemma-300M"
        high_quality = "registration:custom.HQ"
        reranking = "registration:rank"
        lineup = ["gemma-4-E4B-it", "registration:missing", "Qwen4-35B-A3B"]
    "#,
    )
    .unwrap();
    draft.performance.embedding.high_quality_embedding = false;
    let mut baseline = app;
    for mode in [Performance, PowerSaver, Performance] {
        draft.active = mode;
        let projected = draft.project(&baseline);
        assert_eq!(projected.backend_profiles(), draft);
        assert!(!projected.chat.unpinned_auto());
        assert_eq!(
            AutoChat::ReadyOnly.effective(&projected.chat),
            AutoChat::Recommended
        );
        assert_eq!(draft.get(mode).chat.selection(), None);
        baseline.persist_backend_profiles(&draft).unwrap();
        baseline = AppConfig::load(&path).unwrap();
        assert_eq!(baseline.backend_profiles(), draft);
    }
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text.matches("[backend.logical]").count(), 1);
    assert!(!text.contains("-Gufo"));
    draft.logical.chat = None;
    assert!(draft.project(&baseline).chat.unpinned_auto());
    draft.logical.lineup.push(draft.logical.lineup[0].clone());
    assert!(baseline.persist_backend_profiles(&draft).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), text);
}

#[test]
fn failed_projection_does_not_publish_backend_cutover() {
    let (_dir, path, app) = load("");
    // The inference baseline still matches, but the shared UI cannot be decoded.
    let changed = "[ui]\nfont_size = 'large'\n";
    fs::write(&path, changed).unwrap();
    let error = app
        .persist_backend_profiles(&app.backend_profiles())
        .unwrap_err();
    assert!(error.to_string().contains("font_size"));
    assert_eq!(fs::read_to_string(path).unwrap(), changed);
}

#[test]
fn shared_choices_participate_in_every_inference_writer_baseline() {
    let (_dir, path, app) = load(SAVER);
    let mut draft = app.backend_profiles();
    let old = app.persist_backend_profiles(&draft).unwrap();
    AppConfig::load_desktop_profile(&path).unwrap();
    draft.logical =
        toml::from_str(r#"lineup = ["registration:missing", "Qwen4-35B-A3B"]"#).unwrap();
    let saved = old.persist_backend_profiles(&draft).unwrap();
    // An interrupted writer's sibling is not published configuration.
    fs::write(
        path.with_file_name(".u-forge.toml.tmp-interrupted"),
        "[backend",
    )
    .unwrap();
    assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), draft);
    assert_eq!(
        AppConfig::load_desktop_profile(&path)
            .unwrap()
            .backend_profiles(),
        draft
    );
    let text = fs::read_to_string(&path).unwrap();
    assert!(
        old.persist_backend_profiles(&old.backend_profiles())
            .is_err()
    );
    assert!(old.persist_settings(&old).is_err());
    assert!(old.persist_retrieval_settings(4, 5, true).is_err());
    assert!(
        old.persist_lemonade_setup(true, ChatDevice::Auto, None, ReasoningControl::Request)
            .is_err()
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), text);

    saved.persist_retrieval_settings(8, 9, true).unwrap();
    let retrieval = AppConfig::load(&path).unwrap();
    assert_eq!(retrieval.backend_profiles().logical, draft.logical);
    retrieval
        .persist_lemonade_setup(false, ChatDevice::Auto, None, ReasoningControl::Request)
        .unwrap();
    let setup = AppConfig::load(&path).unwrap();
    assert_eq!(setup.backend_profiles().logical, draft.logical);
    let mut edit = setup.clone();
    edit.ui.font_size = 22.0;
    setup.persist_settings(&edit).unwrap();
    let current = AppConfig::load(&path).unwrap();
    assert_eq!(current.backend_profiles().logical, draft.logical);
    let mut next = current.backend_profiles();
    next.logical = toml::from_str(r#"standard = "embeddinggemma-300M""#).unwrap();
    let before_clear = current.persist_backend_profiles(&next).unwrap();
    let original = fs::read_to_string(&path).unwrap();
    assert!(current.persist_backend_profiles(&next).is_err());
    next.sampling.set(
        LogicalModelId("test".into()),
        false,
        SamplingOverrides {
            seed: Some(u64::MAX),
            ..Default::default()
        },
    );
    next.logical = LogicalModels::default();
    assert!(before_clear.persist_backend_profiles(&next).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    next.sampling.set(
        LogicalModelId("test".into()),
        false,
        SamplingOverrides::default(),
    );
    before_clear.persist_backend_profiles(&next).unwrap();
    let cleared = AppConfig::load_desktop_profile(&path).unwrap();
    assert_eq!(cleared.backend_profiles(), next);
    assert!(
        !fs::read_to_string(&path)
            .unwrap()
            .contains("[backend.logical]")
    );
}

#[test]
fn invalid_shared_settings_fail_closed_on_open() {
    let (_dir, path, app) = load("");
    app.persist_backend_profiles(&app.backend_profiles())
        .unwrap();
    let text = fs::read_to_string(&path).unwrap();
    for invalid in [
        "chat = ' '",
        "lineup = ['a', 'b', 'a']",
        "lineup = ['a','b','c','d','e','f','g']",
        "lineup = [' bad']",
        "worker = 'gpu'",
    ] {
        let changed = format!("{text}\n[backend.logical]\n{invalid}\n");
        fs::write(&path, &changed).unwrap();
        assert!(AppConfig::load(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), changed);
    }
}

#[test]
fn remote_chat_requires_independent_consent_even_with_a_retained_pin() {
    let (_dir, path, app) = load(SAVER);
    let mut pair = app.backend_profiles();
    assert!(pair.performance.chat.local_models_only && pair.power_saver.chat.local_models_only);
    let pin = RemoteChat {
        model: "lab.Qwen3-GGUF".into(),
        provider: "lab".into(),
        checkpoint: "Qwen3-GGUF".into(),
    };
    pair.performance.chat.remote_chat = Some(pin.clone());
    pair.performance.chat.local_models_only = false;
    app.persist_backend_profiles(&pair).unwrap();
    let saved = AppConfig::load(&path).unwrap();
    assert!(saved.chat.local_models_only);
    assert_eq!(saved.backend_profiles(), pair);
    pair.active = Performance;
    pair.performance.chat.local_models_only = true;
    saved.persist_backend_profiles(&pair).unwrap();
    let restored = AppConfig::load(&path).unwrap();
    assert!(restored.chat.local_models_only);
    assert_eq!(restored.chat.remote_chat, Some(pin));
}

#[test]
fn lineup_rejects_empty_duplicate_and_excess_ids() {
    for ids in [
        vec![" ".into()],
        vec!["A".into(), "A".into()],
        (0..=ChatLineup::LIMIT).map(|i| i.to_string()).collect(),
    ] {
        assert!(ChatLineup::try_from(ids).is_err());
    }
}

#[test]
fn migration_keeps_only_one_pair_across_two_saves_and_restart() {
    for source in [
        SAVER,
        &SAVER.replace("power_saver", "performance"),
        &SAVER.replace("routing_preference = \"power_saver\"", ""),
    ] {
        let (_dir, path, app) = load(source);
        let legacy = app.chat.mode();
        let mut profiles = app.backend_profiles();
        profiles.active = if legacy == Performance {
            PowerSaver
        } else {
            Performance
        };
        assert_eq!(profiles.performance.workload, WorkloadPlan::default());
        assert_eq!(profiles.power_saver.workload, WorkloadPlan::default());
        profiles.get_mut(legacy).workload.indexing = BackgroundIndexing::Responsive;
        let other = profiles.get_mut(profiles.active);
        assert!(other.models.chat_lineup.ids().is_empty());
        other.models.chat_lineup =
            ChatLineup::try_from(vec!["offline".into(), "local".into()]).unwrap();
        other.workload.auto_chat = AutoChat::PreferReady;
        other.workload.search_admission = SearchAdmission::Immediate;
        assert!(other.chat.selection().is_none());
        assert!(!other.models.load_params.contains_key("custom.model"));
        other.max_loaded_models = 4;
        other.chat.cpu.max_tokens = Some(300);
        other.embedding.high_quality_embedding = true;
        other.selections.high_quality = Some(ExactSelection {
            model: "pending".into(),
            target: ExecutionTarget::Gpu,
        });
        let saved = app.persist_backend_profiles(&profiles).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("# shared"));
        let document: toml::Value = toml::from_str(&text).unwrap();
        assert!(document.get("models").is_none());
        assert!(document["chat"].get("gpu").is_none());
        assert!(document["chat"].get("routing_preference").is_none());
        assert_eq!(saved.backend_profiles(), profiles);
        assert_eq!(saved.workload.auto_chat, AutoChat::PreferReady);
        assert_eq!(saved.workload.indexing, BackgroundIndexing::Throughput);
        assert_eq!(saved.lemonade.max_loaded_models, 4);
        assert_eq!(saved.manual_routing_preference, Some(Performance));
        assert_eq!(
            saved.storage.embedding_dimensions,
            crate::EMBEDDING_DIMENSIONS
        );
        saved.persist_backend_profiles(&profiles).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        let reopened = AppConfig::load(&path).unwrap();
        assert_eq!(reopened.backend_profiles(), profiles);
        profiles.active = legacy;
        let saved = reopened.persist_backend_profiles(&profiles).unwrap();
        assert_eq!(saved.workload.auto_chat, AutoChat::Recommended);
        assert_eq!(saved.workload.indexing, BackgroundIndexing::Responsive);
        assert_eq!(saved.workload.search_admission, SearchAdmission::Bounded);
        assert!(saved.models.chat_lineup.ids().is_empty());
        assert_eq!(saved.chat.gpu.model, app.chat.gpu.model);
        assert!(
            !fs::read_to_string(&path)
                .unwrap()
                .contains("max_context_tokens")
        );
        assert_eq!(saved.reranking.llamacpp_device, LlamaCppDevice::Disabled);
        assert_eq!(
            saved.models.load_params["custom.model"].ctx_size,
            Some(2048)
        );
    }
}

#[test]
fn old_pairs_default_both_plans_and_flat_settings_cannot_drop_a_plan() {
    let (_dir, path, app) = load(SAVER);
    let mut changed = app.clone();
    changed.workload.auto_chat = AutoChat::PreferReady;
    app.persist_settings(&changed).unwrap();
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved.workload, changed.workload);
    let mut document: toml::Table = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    for mode in ["performance", "power_saver"] {
        document["backend"][mode]
            .as_table_mut()
            .unwrap()
            .remove("workload")
            .unwrap();
    }
    let old = toml::to_string(&document).unwrap();
    let (_, _, reopened) = load(&old);
    assert_eq!(reopened.backend_profiles(), app.backend_profiles());
}

#[test]
fn native_cpu_veto_survives_even_when_the_ordinary_lane_permits_cpu() {
    let (_dir, path, app) =
        load("[embedding]\ncpu_enabled = false\n[embedding.standard]\nllamacpp_device = 'cpu'\n");
    app.persist_settings(&app).unwrap();
    let flat = AppConfig::load(&path).unwrap();
    assert!(!flat.embedding.cpu_enabled);
    let saved = flat
        .persist_backend_profiles(&flat.backend_profiles())
        .unwrap();
    assert!(!saved.embedding.cpu_enabled);
    assert_eq!(
        saved.embedding.standard.llamacpp_device,
        LlamaCppDevice::Cpu
    );
    assert!(saved.backend_profiles().power_saver.embedding.cpu_enabled);
}

#[test]
fn explicit_save_before_discovery_prevents_reseeding_or_startup_writes() {
    let (_dir, path, app) = load(include_str!("../../../../defaults/config/u-forge.toml"));
    assert!(!app.lemonade.hardware_profile_initialized);
    let mut pair = app.backend_profiles();
    pair.power_saver.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled;
    pair.sampling.set(
        LogicalModelId("test".into()),
        false,
        SamplingOverrides {
            temperature: Some(0.375),
            ..Default::default()
        },
    );
    let saved = app.persist_backend_profiles(&pair).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    let mut reopened = AppConfig::load(&path).unwrap();
    assert!(!reopened.initialize_hardware_profile(&Default::default()));
    assert_eq!(reopened.backend_profiles(), pair);
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    saved.persist_backend_profiles(&pair).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn conflicting_unknown_or_unrepresentable_edits_never_replace_the_file() {
    let (_dir, path, app) = load(SAVER);
    let mut pair = app.backend_profiles();
    let saved = app.persist_backend_profiles(&pair).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    let mut dropped = saved.clone();
    dropped.inactive_backend = None;
    assert!(saved.persist_settings(&dropped).is_err());
    pair.sampling.legacy[0].values.seed = Some(u64::MAX);
    assert!(saved.persist_backend_profiles(&pair).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    for changed in [
        text.replace("[chat]", "[chat]\nrerank = true"),
        format!("future = 42\n{text}"),
        text.replace("[chat]", "[chat]\ncustom = 42"),
    ] {
        assert!(toml::from_str::<toml::Value>(&changed).is_ok());
        fs::write(&path, &changed).unwrap();
        assert!(
            saved
                .persist_backend_profiles(&saved.backend_profiles())
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), changed);
    }
}

#[test]
fn clears_optional_settings_in_both_profiles_and_removes_inline_load_params() {
    let (_dir, path, app) = load(
        "chat = { gpu = { model = 'old', stop = ['end'], seed = 4 }, system_prompt = 'shared' }\nmodels = { load_params = { a = {ctx_size = 32}, b = {batch_size = 64} } }\n",
    );
    let mut pair = app.backend_profiles();
    for mode in [Performance, PowerSaver] {
        let profile = pair.get_mut(mode);
        profile.embedding.native_cpu_standard_model = Some("private".into());
        profile.selections.standard = Some(ExactSelection {
            model: "same".into(),
            target: if mode == Performance {
                ExecutionTarget::Gpu
            } else {
                ExecutionTarget::Cpu
            },
        });
    }
    let saved = app.persist_backend_profiles(&pair).unwrap();
    assert_eq!(saved.backend_profiles(), pair);
    for mode in [Performance, PowerSaver] {
        let profile = pair.get_mut(mode);
        profile.embedding.native_cpu_standard_model = None;
        profile.selections.standard = None;
    }
    pair.performance.chat.select(None);
    pair.performance.chat.gpu.stop = None;
    pair.sampling.legacy.clear();
    pair.performance.models.load_params.remove("a");
    pair.performance
        .models
        .load_params
        .get_mut("b")
        .unwrap()
        .batch_size = None;
    let cleared = saved.persist_backend_profiles(&pair).unwrap();
    cleared.persist_backend_profiles(&pair).unwrap();
    let reopened = AppConfig::load(&path).unwrap();
    assert_eq!(reopened.backend_profiles(), pair);
    assert_eq!(reopened.chat.system_prompt, "shared");
}

#[test]
fn inactive_generation_conflicts_but_shared_edits_rebase_and_old_writers_stay_paired() {
    let (_dir, path, app) = load(SAVER);
    let pair = app.backend_profiles();
    fs::write(&path, SAVER.replace("Campaign prompt", "New prompt")).unwrap();
    let saved = app.persist_backend_profiles(&pair).unwrap();
    assert_eq!(saved.chat.system_prompt, "New prompt");
    let mut external = pair.clone();
    external.performance.chat.cpu.max_tokens = Some(500);
    let latest = saved.persist_backend_profiles(&external).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(saved.persist_backend_profiles(&pair).is_err());
    assert!(saved.persist_settings(&saved).is_err());
    assert!(saved.persist_retrieval_settings(1, 2, true).is_err());
    assert!(
        saved
            .persist_lemonade_setup(false, ChatDevice::Auto, None, ReasoningControl::Request)
            .is_err()
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    latest
        .persist_lemonade_setup(true, ChatDevice::Cpu, Some("new"), ReasoningControl::Reload)
        .unwrap();
    let setup = AppConfig::load(&path).unwrap();
    assert_eq!(setup.chat.cpu.model.as_deref(), Some("new"));
    setup.persist_retrieval_settings(16, 17, true).unwrap();
    let retrieval = AppConfig::load(&path).unwrap();
    assert!(retrieval.chat.rerank);
    assert_eq!(retrieval.chat.fts_limit, 16);
    let mut draft = retrieval.clone();
    draft.chat.cpu.model = None;
    draft.ui.font_size = 19.0;
    retrieval.persist_settings(&draft).unwrap();
    let final_config = AppConfig::load(&path).unwrap();
    assert_eq!(final_config.backend_profiles(), draft.backend_profiles());
    assert_eq!(
        final_config.backend_profiles().performance,
        external.performance
    );
    assert_eq!(final_config.ui.font_size, 19.0);
}
